"""Native tray and GPUI manager smoke tests, including process lifetime and usage."""
import ctypes
from ctypes import wintypes as w
import json
import os
from pathlib import Path
import socketserver
import subprocess
import sys
import threading
import time
import unittest
import uuid

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'tests/native'))
from windows_profile import windows_profile

BINARY = ROOT / 'target/release/guac-bridge.exe'
user32 = ctypes.WinDLL('user32', use_last_error=True)
user32.FindWindowW.argtypes = [w.LPCWSTR, w.LPCWSTR]
user32.FindWindowW.restype = w.HWND
user32.PostMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
user32.SendMessageW.argtypes = [w.HWND, w.UINT, w.WPARAM, w.LPARAM]
user32.SendMessageW.restype = ctypes.c_ssize_t
user32.IsWindowVisible.argtypes = [w.HWND]
user32.GetWindowRect.argtypes = [w.HWND, ctypes.POINTER(w.RECT)]
user32.MoveWindow.argtypes = [w.HWND, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, w.BOOL]


def wait_for(check, timeout=12):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(.05)
    raise AssertionError('Timed out waiting for native manager state')


def tray():
    name = Path(os.environ['GUAC_BRIDGE_TEST_PROFILE']).name
    return user32.FindWindowW(f'GuacBridgeManager [{name}]', None)


def manager():
    name = Path(os.environ['GUAC_BRIDGE_TEST_PROFILE']).name
    return user32.FindWindowW(None, f'Guac Bridge — running bridges [{name}]')


def ui(hwnd, invoke=None, *, focus=None):
    args = ['powershell.exe', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File',
        str(ROOT / 'tests/windows/uia.ps1'), '-Window', str(hwnd)]
    if invoke:
        args += ['-Invoke', invoke]
    if focus:
        args += ['-Focus', focus]
    return subprocess.check_output(args, timeout=20).decode(errors='replace')


class TrayTests(unittest.TestCase):
    def setUp(self):
        self.profile = self.enterContext(windows_profile())

    def test_cli_starts_without_ui_activation(self):
        result = subprocess.run([str(BINARY), '--version'], capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(b'guac-bridge', result.stdout)
        self.assertFalse(tray())
        self.assertFalse(manager())
        self.assertFalse((self.profile / 'data/tray.lock').exists())

    def test_bridge_launches_tray_before_remote_initialization(self):
        release = threading.Event()
        class PendingLogin(socketserver.BaseRequestHandler):
            def handle(self):
                release.wait(20)
        server = socketserver.ThreadingTCPServer(('127.0.0.1', 0), PendingLogin)
        server.daemon_threads = True
        threading.Thread(target=server.serve_forever, daemon=True).start()
        child = subprocess.Popen([str(BINARY), 'ssh', f'http://127.0.0.1:{server.server_address[1]}',
            '--connection-id', 'test', '--data-source', 'mysql',
            '--user', 'test', '--no-keyring', '--foreground', '--port', '0'],
            env={**os.environ, 'GUAC_BRIDGE_PASSWORD': 'test', 'NO_PROXY': '127.0.0.1'})
        try:
            hwnd = wait_for(tray)
            self.assertIsNone(child.poll(), 'Tray must start while login is still pending')
            self.assertFalse(user32.IsWindowVisible(hwnd))
        finally:
            child.terminate()
            child.wait(timeout=5)
            release.set()
            server.shutdown()
            server.server_close()
            hwnd = tray()
            if hwnd:
                user32.PostMessageW(hwnd, 0x111, 105, 0)
                wait_for(lambda: not tray())

    def test_prepare_update_waits_for_tray_process_exit(self):
        child = subprocess.Popen([str(BINARY), 'tray'])
        try:
            wait_for(manager, timeout=30)
            result = subprocess.run([str(BINARY), 'prepare-update'], capture_output=True, timeout=30)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertEqual(child.wait(timeout=3), 0)
            self.assertFalse(manager(), 'Update must close the GPUI process too')
        finally:
            if child.poll() is None:
                child.terminate()
                child.wait(timeout=5)

    def test_discovery_singleton_hide_reopen_and_exit(self):
        tokens = {mode: str(uuid.uuid4()) for mode in ('ssh', 'rdp', 'tcp')}
        replacement = str(uuid.uuid4())
        inspected = set()
        stopped = []

        class Control(socketserver.StreamRequestHandler):
            def handle(self):
                request = json.loads(self.rfile.readline(1024))
                token = request.get('token')
                if token not in tokens.values() and token != replacement:
                    return
                if request['command'] == 'inspect':
                    inspected.add(token)
                    self.wfile.write(json.dumps(dict(uptime_ms=5000, uploaded=2048,
                        downloaded=4096, connections=1, total_connections=3,
                        idle_ms=0)).encode() + b'\n')
                else:
                    if request['command'] == 'stop':
                        stopped.append(token)
                    self.wfile.write(b'OK\n')

        server = socketserver.ThreadingTCPServer(('127.0.0.1', 0), Control)
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        directory = self.profile / 'data'
        def register(mode, port, target, token):
            state = dict(
                pid=os.getpid(), control=server.server_address[1], token=token,
                identity='tray-smoke-test', username='frog-user',
                jump_url='https://guac.example/guacamole/#/client/MQBjAG15c3Fs?token=never-display',
                mode=mode, port=port, target=target, version='test', executable=str(BINARY),
                instance=str(uuid.uuid4()), log=None,
            )
            path = directory / f'{mode}-{port}.json'
            path.write_text(json.dumps(state))
            return path

        ssh = register('ssh', 65534, 'smoke-test:8000', tokens['ssh'])
        rdp = register('rdp', 65533, 'rdp-smoke-test:3389', tokens['rdp'])
        tcp = register('tcp', 65532, 'tcp-smoke-test:5432', tokens['tcp'])
        child = None
        try:
            child = subprocess.Popen([str(BINARY), 'tray', '--background'])
            hwnd = wait_for(tray)
            self.assertFalse(user32.IsWindowVisible(hwnd))
            self.assertFalse(manager(), 'Background tray must not open the manager')
            subprocess.run([str(BINARY), 'tray'], check=True, timeout=10)
            window = wait_for(manager, timeout=30)
            content = wait_for(lambda: (value if 'Upload' in value else None)
                if (value := ui(window)) else None, timeout=30)
            self.assertIn('SSH', content)
            self.assertIn('RDP', content)
            self.assertIn('TCP', content)
            self.assertIn('Local 65532', content)
            self.assertIn('Local 65533', content)
            self.assertIn('Gateway Guacamole', content)
            self.assertNotIn('[Guacamole]', content)
            self.assertIn('2.0 KiB', content)
            self.assertIn('Download', content)
            self.assertIn('4.0 KiB', content)
            self.assertIn('https://guac.example/guacamole/#/client/MQBjAG15c3Fs', content)
            self.assertIn('frog-user', content)
            self.assertIn('127.0.0.1:65533', content)
            self.assertIn('rdp-smoke-test:3389', content)
            self.assertNotIn('never-display', content)
            for token in tokens.values():
                self.assertNotIn(token, content)
            self.assertNotIn('Bridge details', content)
            # Keep the full window within the runner's small virtual desktop.
            user32.MoveWindow(window, 10, 10, min(1000, user32.GetSystemMetrics(0) - 20),
                min(680, user32.GetSystemMetrics(1) - 50), True)
            subprocess.run(['powershell.exe', '-NoProfile', '-ExecutionPolicy', 'Bypass',
                '-File', str(ROOT / 'tests/windows/uia.ps1'), '-Window', str(window),
                '-Screenshot', str(ROOT / 'manager-preview.png')], check=True, timeout=20)
            # A second launch raises the same UI process.
            subprocess.run([str(BINARY), 'ui'], check=True, timeout=10)
            self.assertEqual(manager(), window)
            ui(window, 'Stop All')
            dialog = wait_for(lambda: (value if 'Disconnect and stop' in (value := ui(window)) else None))
            self.assertIn('Stop all 3 bridges?', dialog)
            self.assertFalse(stopped, 'Stop All must wait for confirmation')
            ui(window, 'Cancel')
            wait_for(lambda: 'Disconnect and stop' not in ui(window))
            self.assertFalse(stopped, 'Cancel must leave all bridges running')
            ui(window, 'Stop bridge')
            self.assertIn('Disconnect and stop', ui(window))
            self.assertFalse(stopped, 'Confirmation must precede stop')
            ui(window, 'Cancel')
            self.assertNotIn('Disconnect and stop', ui(window))
            # Resizing the native window preserves its content and constraints.
            user32.MoveWindow(window, 20, 20, 800, 460, True)
            initial = w.RECT()
            user32.GetWindowRect(window, ctypes.byref(initial))
            user32.SendMessageW(window, 0x112, 0xF030, 0)
            enlarged = w.RECT()
            user32.GetWindowRect(window, ctypes.byref(enlarged))
            self.assertGreater(enlarged.right - enlarged.left, initial.right - initial.left)
            self.assertIn('Upload', ui(window))
            user32.SendMessageW(window, 0x112, 0xF120, 0)
            # Both WM_CLOSE and X / Alt+F4 close only the manager process.
            for message, command in ((0x10, 0), (0x112, 0xF060)):
                user32.PostMessageW(window, message, command, 0)
                wait_for(lambda: not manager())
                self.assertIsNone(child.poll(), 'Closing the manager must preserve the tray process')
                self.assertEqual(tray(), hwnd)
                self.assertFalse(stopped)
                subprocess.run([str(BINARY), 'tray'], check=True, timeout=10)
                window = wait_for(manager, timeout=30)
                wait_for(lambda: '4.0 KiB' in ui(window), timeout=30)
            # Scope keyboard input to the test window, even on a developer desktop.
            ui(window, focus='Filter bridges')
            for char in '65534':
                user32.SendMessageW(window, 0x0102, ord(char), 1)  # WM_CHAR
            wait_for(lambda: 'Local 65534' in (text := ui(window))
                     and 'Local 65533' not in text and 'Local 65532' not in text)
            ui(window, 'Stop All')
            wait_for(lambda: 'Stop all 3 bridges?' in ui(window))
            # The manager sees a new instance at the same port before confirmation.
            register('tcp', 65532, 'replacement:5432', replacement)
            wait_for(lambda: replacement in inspected)
            self.assertFalse(stopped)
            ui(window, 'Disconnect and stop')
            wait_for(lambda: len(stopped) == 3)
            self.assertCountEqual(stopped, tokens.values())

            user32.PostMessageW(hwnd, 0x111, 105, 0)
            self.assertEqual(child.wait(timeout=20), 0)
            self.assertFalse(manager(), 'Exit tray closes the manager too')
            self.assertTrue(ssh.exists())
            self.assertCountEqual(stopped, tokens.values())
        finally:
            if child and child.poll() is None:
                host = tray()
                if host:
                    user32.PostMessageW(host, 0x111, 105, 0)
                try:
                    child.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    child.terminate()
                    child.wait(timeout=5)
            log = directory / 'manager.log'
            if log.exists() and log.stat().st_size:
                print('Manager diagnostics:', log.read_text(errors='replace'))
            for path in (ssh, rdp, tcp):
                path.unlink(missing_ok=True)
            server.shutdown()
            server.server_close()
            worker.join(timeout=5)


if __name__ == '__main__':
    unittest.main()
