import asyncio
import contextlib
import hashlib
import json
import os
import re
import signal
import shutil
from pathlib import Path
import tempfile
import unittest
import tomllib
import aiohttp
from aiohttp import web
from gateway import Gateway

ROOT = Path(__file__).resolve().parents[2]
BINARY = ROOT / 'target/release/guac-bridge'
VERSION = tomllib.loads((ROOT / 'Cargo.toml').read_text())['workspace']['package']['version']
AGENT = ROOT / 'crates/guac-bridge/assets/guac-bridge-agent-linux-x86_64'


class NativeTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.home = Path(self.temp.name)
        self.gateway = Gateway(self.home)
        self.url = await self.gateway.start()
        self.children = []
        self.servers = []

    async def asyncTearDown(self):
        for child in self.children:
            if child.returncode is None:
                if child.stdin:
                    with contextlib.suppress(BrokenPipeError,ConnectionResetError):
                        child.stdin.write(b'quit\n')
                        await child.stdin.drain()
                try:
                    await asyncio.wait_for(child.wait(), 5)
                except TimeoutError:
                    child.kill()
                    await child.wait()
        await self.gateway.close()
        for server in self.servers:
            server.close()
            await server.wait_closed()
        self.temp.cleanup()

    def env(self):
        return dict(os.environ, GUAC_BRIDGE_PASSWORD='test', NO_PROXY='127.0.0.1,localhost', HOME=str(self.home), XDG_DATA_HOME=str(self.home/'data'))

    async def target(self, handler, host='127.0.0.1'):
        async def serve(reader, writer):
            try:
                await handler(reader, writer)
            finally:
                writer.close()
                with contextlib.suppress(OSError):
                    await writer.wait_closed()
        server = await asyncio.start_server(serve, host, 0)
        self.servers.append(server)
        return server.sockets[0].getsockname()[1]

    async def child(self, *extra, mode='ssh', foreground=True):
        command = [str(BINARY), mode]
        if foreground and not any(flag in extra for flag in ('--status',)):
            command += ['--foreground']
        command += [self.url, '--user', 'test', '--no-keyring', '--startup-delay', '0', *map(str, extra)]
        child = await asyncio.create_subprocess_exec(*command, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE, env=self.env())
        self.children.append(child)
        return child

    async def result(self, process, expected=0, timeout=30):
        stdout, stderr = await asyncio.wait_for(process.communicate(), timeout)
        output = (stdout + stderr).decode()
        self.assertEqual(process.returncode, expected, output)
        return output

    async def cli(self, *args, expected=0, timeout=30):
        process = await asyncio.create_subprocess_exec(
            str(BINARY), *map(str, args), env=self.env(),
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE,
        )
        self.children.append(process)
        return await self.result(process, expected, timeout)

    async def managed(self, *flags, mode='ssh', expected=0):
        child = await self.child(*flags, mode=mode, foreground=False)
        return await self.result(child, expected)

    async def stop_bridge(self, port=None, all=False, host=None):
        flags = ['all'] if all else ['--port', port]
        if host is not None:
            flags += ['--host', host]
        return await self.cli('stop', *flags)

    async def wait_ready(self, child, timeout=20):
        lines = []
        async with asyncio.timeout(timeout):
            while line := await child.stderr.readline():
                lines.append(line)
                if b'Bridge ready on ' in line:
                    return b''.join(lines).decode()
        self.fail(b''.join(lines).decode() or 'Bridge exited before readiness')

    async def foreground_bridge(self, target, mode):
        child = await self.child('--port', 0, '--remote-port', target, mode=mode)
        ready = await self.wait_ready(child)
        port = re.search(r'Bridge ready on 127\.0\.0\.1:(\d+)', ready)
        self.assertIsNotNone(port, ready)
        return child, int(port[1])

    async def bridge(self, target, mode='ssh', *extra):
        child = await self.child('--port', '0', '--remote-port', str(target), '--benchmark-control', *extra, mode=mode)
        line = await asyncio.wait_for(child.stdout.readline(), 20)
        if not line:
            self.fail((await child.stderr.read()).decode())
        return child, json.loads(line)['endpoint']

    async def echo(self, reader, writer):
        data = await reader.read()
        writer.write(data)
        await writer.drain()
        writer.write_eof()

    async def roundtrip(self, port, data):
        reader, writer = await asyncio.open_connection('127.0.0.1', port)
        writer.write(data)
        await writer.drain()
        writer.write_eof()
        result = await asyncio.wait_for(reader.read(), 10)
        writer.close()
        await writer.wait_closed()
        self.assertEqual(result, data)

    async def finish(self, child):
        child.stdin.write(b'quit\n')
        await child.stdin.drain()
        await asyncio.wait_for(child.wait(), 5)
        error = (await child.stderr.read()).decode()
        self.assertEqual(child.returncode, 0, error)
        return error

    async def test_list_empty_and_unresponsive(self):
        self.assertIn('No registered bridges', await self.cli('list', timeout=5))
        directory = self.home/'data'/'guac-bridge'
        directory.mkdir(parents=True, exist_ok=True)
        # A control socket that closes without replying stays visible as unresponsive.
        requests = []

        async def unresponsive(reader, writer):
            requests.append(json.loads(await reader.readline())['command'])

        port = await self.target(unresponsive)
        (directory/'ssh-2222.json').write_text(json.dumps(dict(
            pid=1, control=port, token='private-control-token', identity='offline', username='test-user',
            mode='ssh', port=2222, target='127.0.0.1:22', jump_url='https://guac.example/',
            instance='offline-instance', version=VERSION, executable=str(BINARY), log=None)))
        await self.stop_bridge(2223)
        self.assertEqual(requests, [], 'A targeted stop must skip unrelated control sockets')
        text = await self.cli('list', timeout=5)
        self.assertEqual(requests, ['inspect'])
        self.assertIn('Unresponsive', text)
        self.assertIn('https://guac.example/', text)
        self.assertIn('test-user', text)
        self.assertIn('ssh://127.0.0.1:2222', text)
        self.assertNotIn('private-control-token', text)
        self.assertTrue((directory/'ssh-2222.json').exists())
        old = json.loads((directory/'ssh-2222.json').read_text())
        old.update(mode='http',port=8000,target='127.0.0.1:443',https=True,instance='old-http')
        (directory/'http-8000.json').write_text(json.dumps(old))
        text=await self.cli('list', timeout=5)
        self.assertIn('tcp://127.0.0.1:8000',text)
        old.update(mode='llm',port=8001,target='127.0.0.1:8000',instance='old-llm')
        (directory/'llm-8001.json').write_text(json.dumps(old))
        text=await self.cli('list', timeout=5)
        self.assertIn('tcp://127.0.0.1:8001',text)
        self.assertNotIn('LLM',text)
        self.assertIn('TCP',text)


    async def test_prepare_update_stops_all_foreground_bridges(self):
        target = await self.target(self.echo)
        for mode in ('tcp', 'ssh', 'rdp'):
            await self.foreground_bridge(target, mode)
        self.assertIn('Bridges and tray stopped', await self.cli('prepare-update', timeout=25))
        for child in self.children:
            await asyncio.wait_for(child.wait(), 5)
            self.assertEqual(child.returncode, 0)
        self.assertEqual(list((self.home/'data'/'guac-bridge').glob('*.json')), [])

    async def test_update_gate_blocks_new_bridge_start(self):
        import fcntl
        directory = self.home/'data'/'guac-bridge'
        directory.mkdir(parents=True)
        with (directory/'update.lock').open('w') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            child = await self.child('--port', '0', '--remote-port', 22)
            await asyncio.wait_for(child.wait(), 5)
            self.assertNotEqual(child.returncode, 0)
            self.assertIn('update is in progress', (await child.stderr.read()).decode())

    async def test_startup_gate_blocks_update_until_released(self):
        import fcntl
        directory = self.home/'data'/'guac-bridge'
        directory.mkdir(parents=True)

        with (directory/'update.lock').open('w') as lock:
            fcntl.flock(lock, fcntl.LOCK_SH)
            text = await self.cli('prepare-update', expected=1, timeout=5)
            self.assertIn('A bridge is still starting', text)

        self.assertIn('Bridges and tray stopped', await self.cli('prepare-update', timeout=5))

    async def test_update_waits_without_filling_a_busy_managers_queue(self):
        import fcntl
        import socket
        directory = self.home/'data'/'guac-bridge'
        directory.mkdir(parents=True)
        with (directory/'manager.lock').open('w') as lock, \
                socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as receiver:
            fcntl.flock(lock, fcntl.LOCK_EX)
            receiver.bind(str(directory/'manager.sock'))
            receiver.setblocking(False)
            process = await asyncio.create_subprocess_exec(
                str(BINARY), 'prepare-update', env=self.env(),
                stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT)
            self.children.append(process)
            message = await asyncio.wait_for(asyncio.get_running_loop().sock_recv(receiver, 8), 3)
            self.assertEqual(message, b'quit')
            # Keep the host lock while the window finishes initializing.
            await asyncio.sleep(.35)
            self.assertIsNone(process.returncode)
            with self.assertRaises(BlockingIOError):
                receiver.recv(8)
        output, _ = await asyncio.wait_for(process.communicate(), 5)
        self.assertEqual(process.returncode, 0, output)

    async def test_tray_launch_on_create_reuse_and_foreground(self):
        # The probe stands in for the desktop binary. A graphical session is
        # unnecessary, and the test cannot open or stop the user's desktop.
        client = self.home / 'guac-bridge'
        marker = self.home / 'launches'
        shutil.copy2(BINARY, client)
        companion = self.home / 'guac-bridge-ui'
        companion.write_text(
            '#!/bin/sh\n'
            'if [ -n "$GUAC_BRIDGE_PASSWORD$GUAC_BRIDGE_SERVER_PASSWORD" ]; then '
            'echo unexpected-password >> "$HOME/launches"; fi\n'
            'printf "%s\\n" "$*" >> "$HOME/launches"\n')
        companion.chmod(0o700)
        env = dict(self.env(), DISPLAY=':test', GUAC_BRIDGE_SERVER_PASSWORD='test')
        port, target = await self.free_port(), await self.target(self.echo)
        args = ['ssh', self.url, '--user', 'test', '--no-keyring', '--startup-delay', '0',
                '--port', str(port), '--remote-port', str(target)]

        async def run(*command):
            process = await asyncio.create_subprocess_exec(
                str(client), *command, env=env, stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE)
            self.children.append(process)
            stdout, stderr = await asyncio.wait_for(process.communicate(), 30)
            self.assertEqual(process.returncode, 0, stdout + stderr)
            return stdout + stderr

        async def expect_launches(count):
            for _ in range(150):
                if marker.exists() and len(marker.read_text().splitlines()) >= count:
                    break
                await asyncio.sleep(.02)
            self.assertTrue(marker.exists(), 'No desktop companion launch')
            self.assertEqual(marker.read_text().splitlines(), ['--background'] * count)

        try:
            self.assertIn(b'Bridge ready', await run(*args))
            await expect_launches(1)
            self.assertIn(b'already running', await run(*args))
            await expect_launches(2)
            await run('ssh', '--status', '--port', str(port))
            await run('list')
            await run('stop', '--port', str(port))
            await expect_launches(2)
            foreground = await asyncio.create_subprocess_exec(
                str(client), *args, '--foreground', env=env, stdout=asyncio.subprocess.PIPE,
                stderr=asyncio.subprocess.PIPE)
            self.children.append(foreground)
            await expect_launches(3)
            await asyncio.wait_for(foreground.stderr.readuntil(b'Bridge ready'), 30)
            await self.roundtrip(port, b'foreground bridge with desktop companion')
            await run('stop', '--port', str(port))
            self.assertEqual(await asyncio.wait_for(foreground.wait(), 10), 0)
            await expect_launches(3)
        finally:
            await self.stop_bridge(all=True)

    async def test_tray_registration_usage_and_authenticated_stop(self):
        target = await self.target(self.echo)
        for mode in ('tcp', 'ssh', 'rdp'):
            with self.subTest(mode=mode):
                child, port = await self.foreground_bridge(target, mode)
                registration = self.home/'data'/'guac-bridge'/f'{mode}-{port}.json'
                state = json.loads(registration.read_text())
                self.assertEqual(state['mode'], mode)
                self.assertEqual(state['port'], port)
                self.assertEqual(state['pid'], child.pid)
                self.assertTrue(state['instance'])
                self.assertEqual(state['jump_url'], self.url)
                text = await self.cli('list', timeout=5)
                self.assertIn(mode.upper(), text)
                self.assertIn('Guacamole', text)
                self.assertNotIn('[Guacamole]', text)
                self.assertIn(self.url, text)
                self.assertIn('test', text)
                self.assertIn(f'127.0.0.1:{port}', text)
                self.assertIn(f'127.0.0.1:{target} (on server)', text)
                self.assertNotIn(state['token'], text)

                async def control(command, token=state['token']):
                    reader, writer = await asyncio.open_connection('127.0.0.1', state['control'])
                    writer.write((json.dumps(dict(command=command, token=token))+'\n').encode())
                    await writer.drain()
                    response = await asyncio.wait_for(reader.readline(), 3)
                    writer.close()
                    await writer.wait_closed()
                    return response

                self.assertEqual(await control('stop', 'incorrect'), b'')
                self.assertIsNone(child.returncode)
                self.assertEqual(await control('status'), b'OK\n')
                initial = json.loads(await control('inspect'))
                self.assertEqual(initial['uploaded'], 0)
                payload = bytes(range(256))*512
                await self.roundtrip(port, payload)
                for _ in range(100):
                    final = json.loads(await control('inspect'))
                    if final['connections'] == 0:
                        break
                    await asyncio.sleep(.02)
                self.assertEqual(final['uploaded'], len(payload))
                self.assertEqual(final['downloaded'], len(payload))
                self.assertEqual(final['connections'], 0)
                self.assertEqual(final['total_connections'], 1)
                self.assertIsNotNone(final['idle_ms'])
                self.assertNotIn('token', final)
                self.assertEqual(await control('stop'), b'OK\n')
                await asyncio.wait_for(child.wait(), 5)
                self.assertEqual(child.returncode, 0, (await child.stderr.read()).decode())
                self.assertFalse(registration.exists())

    async def test_reliable_recovers_loss_corruption_and_duplicates(self):
        target = await self.target(self.echo)
        child, port = await self.bridge(target, 'tcp')
        term = self.gateway.terminals[-1]
        term.live_faults = ['drop', 'corrupt', 'duplicate']
        await asyncio.wait_for(asyncio.gather(
            self.roundtrip(port, bytes(range(256))*8192),
            self.roundtrip(port, b'second-stream'*120000)), 30)
        error = await self.finish(child)
        self.assertEqual(term.applied_faults, ['drop', 'corrupt', 'duplicate'])
        self.assertIn('reliable input recovery', error)
        self.assertIn('--input-window', error)

    async def test_reliable_permanent_loss_has_bounded_actionable_error(self):
        child, port = await self.bridge(await self.target(self.echo), 'ssh',
                                        '--connect-timeout', '2')
        self.gateway.terminals[-1].drop_live_data = True
        reader, writer = await asyncio.open_connection('127.0.0.1', port)
        writer.write(bytes(range(256))*2048)
        with contextlib.suppress(ConnectionResetError):
            await writer.drain()
        await asyncio.wait_for(child.wait(), 10)
        error = (await child.stderr.read()).decode()
        self.assertNotEqual(child.returncode, 0, error)
        self.assertIn('--input-window', error)
        writer.close()
        with contextlib.suppress(ConnectionResetError):
            await writer.wait_closed()

    async def test_terminal_upload_uses_one_progress_row(self):
        import pty
        master, slave = pty.openpty()
        child = await asyncio.create_subprocess_exec(str(BINARY), 'ssh', '--foreground', self.url,
            '--user', 'test', '--no-keyring', '--startup-delay', '0', '--port', '0',
            '--remote-port', str(await self.target(self.echo)), stderr=slave,
            stdout=asyncio.subprocess.DEVNULL, env=self.env())
        self.children.append(child)
        os.close(slave)
        os.set_blocking(master, False)
        output = bytearray()
        try:
            async def ready():
                while b'Bridge ready on' not in output:
                    with contextlib.suppress(BlockingIOError):
                        output.extend(os.read(master, 65536))
                    await asyncio.sleep(.01)
            await asyncio.wait_for(ready(), 15)
            self.assertEqual(sum(b'Helper upload:' in row for row in output.split(b'\n')), 1)
            self.assertIn(b'100% [========================]', output)
            self.assertIn(f'v{VERSION}'.encode(), output)
            self.assertNotIn(b'remote confirmed', output)
            child.send_signal(signal.SIGINT)
            await asyncio.wait_for(child.wait(), 5)
            self.assertEqual(child.returncode, 0)
        finally:
            os.close(master)

    async def test_debug_logs_exclude_payload_and_preserve_transfer(self):
        target = await self.target(self.echo)
        local_log = self.home/'client.log'
        remote_log = self.home/'helper.log'
        child, port = await self.bridge(target, 'ssh', '--debug-log', local_log,
                                        '--server-debug-log', remote_log)
        secret = b'PAYLOAD_MUST_NEVER_APPEAR_IN_LOG'
        await self.roundtrip(port, secret * 40000)
        await self.finish(child)
        for log in (local_log, remote_log):
            data = log.read_text()
            self.assertIn('kind=Opened', data)
            self.assertIn('tx_bytes=', data)
            self.assertIn('next=', data)
            self.assertNotIn(secret.decode(), data)
            self.assertNotIn('kind=Data', data)
            self.assertNotIn('kind=Credit', data)
            self.assertEqual(log.stat().st_mode & 0o777, 0o600)
        self.assertIn('reliable tx record=', local_log.read_text())
        self.assertIn('kind=InputAck next=', local_log.read_text())
        self.assertIn('reliable rx record=', remote_log.read_text())

    async def test_remote_debug_log_setup_error_reaches_client(self):
        child = await self.child('--port', '0', '--server-debug-log',
                                 self.home/'missing-directory/log.txt')
        await asyncio.wait_for(child.wait(), 15)
        self.assertNotEqual(child.returncode, 0)
        error = (await child.stderr.read()).decode()
        self.assertIn('Remote helper failed:', error)
        self.assertIn('Cannot initialize remote debug log', error)

    async def test_remote_console_noise_recovers_without_closing_channels(self):
        child, port = await self.bridge(await self.target(self.echo))
        sockets = [await asyncio.open_connection('127.0.0.1', port) for _ in range(2)]
        await asyncio.sleep(.1)
        os.write(self.gateway.terminals[0].fd, b'\x1d\x00')
        for reader, writer in sockets:
            writer.write(b'survives console noise')
            await writer.drain()
            writer.write_eof()
            self.assertEqual(await asyncio.wait_for(reader.read(), 10), b'survives console noise')
            writer.close()
            await writer.wait_closed()
        error = await self.finish(child)
        self.assertIn('rejected_records=1', error)
        self.assertIn('--input-window', error)

    async def test_gateway_input_window_is_independent_of_tcp_credits(self):
        target = await self.target(self.echo)
        for window, input_window in [(32, 2), (1, 8)]:
            with self.subTest(window=window, input_window=input_window):
                child, port = await self.bridge(target, 'ssh', '--window', window,
                                               '--input-window', input_window)
                self.gateway.hold_input_acks = True
                reader, writer = await asyncio.open_connection('127.0.0.1', port)
                payload = bytes(range(256))*4096
                writer.write(payload)
                await writer.drain()
                async def paused():
                    while len(self.gateway.held_input_acks) < input_window:
                        await asyncio.sleep(.01)
                await asyncio.wait_for(paused(), 5)
                await asyncio.sleep(.1)
                self.assertEqual(len(self.gateway.held_input_acks), input_window)
                # Release real gateway ACKs and verify that the exact stream resumes.
                self.gateway.hold_input_acks = False
                for ack in self.gateway.held_input_acks:
                    await self.gateway.terminals[-1].output.put(ack)
                self.gateway.held_input_acks.clear()
                writer.write_eof()
                self.assertEqual(await asyncio.wait_for(reader.read(), 10), payload)
                writer.close()
                await writer.wait_closed()
                await self.finish(child)

    async def test_first_upload_cache_reuse_and_repair(self):
        target = await self.target(self.echo)
        payload = bytes(range(256))*4096 + b'\x1b]482203;\x07'
        child, port = await self.bridge(target)
        await self.roundtrip(port, payload)
        await self.finish(child)
        cache = self.home/'cache/guac-bridge/helpers'/hashlib.sha256(AGENT.read_bytes()).hexdigest()
        self.assertEqual(cache.read_bytes(), AGENT.read_bytes())
        self.assertEqual(cache.stat().st_mode & 0o777, 0o700)
        self.assertGreater(self.gateway.terminals[0].upload_bytes, AGENT.stat().st_size)
        child, port = await self.bridge(target)
        self.assertLess(self.gateway.terminals[1].upload_bytes, 3900)
        await self.roundtrip(port, b'cached')
        await self.finish(child)
        # The CLI can exit before the remote helpers finish shutting down.
        # Linux rejects writes to their shared executable until both exit.
        for terminal in self.gateway.terminals:
            self.assertEqual(await asyncio.wait_for(terminal.proc.wait(), 5), 0)
        cache.write_bytes(b'corrupted')
        child, port = await self.bridge(target)
        self.assertEqual(cache.read_bytes(), AGENT.read_bytes())
        await self.roundtrip(port, b'repaired')
        await self.finish(child)

    async def test_managed_connection_limit_and_remote_half_close(self):
        results = asyncio.Queue()

        async def target(reader, writer):
            writer.write(b'hello')
            await writer.drain()
            writer.write_eof()
            await results.put(await reader.read())

        port = await self.free_port()
        await self.managed('--port', port, '--remote-port', await self.target(target),
                           '--max-connections', 4)

        async def connect():
            reader, writer = await asyncio.open_connection('127.0.0.1', port)
            self.addCleanup(writer.close)
            return await reader.read(), writer

        try:
            async with asyncio.timeout(10):
                channels = await asyncio.gather(*(connect() for _ in range(4)))
                self.assertEqual([data for data, _ in channels], [b'hello'] * 4)
                # The remote half-close leaves all four uploads active. A fifth
                # socket must be refused without disturbing those uploads.
                with contextlib.suppress(ConnectionResetError):
                    self.assertEqual((await connect())[0], b'')
                for _, writer in channels:
                    writer.write(b'late upload')
                    writer.write_eof()
                for _ in channels:
                    self.assertEqual(await results.get(), b'late upload')
        finally:
            await self.stop_bridge(port)

    async def generic_http_roundtrip(self, tls):
        import ssl
        ssl_server = ssl_client = None
        names = []
        if tls:
            cert, key = self.home/'cert.pem', self.home/'key.pem'
            process = await asyncio.create_subprocess_exec('openssl','req','-x509','-newkey','rsa:2048','-nodes',
                '-days','1','-subj','/CN=service.test','-addext','subjectAltName=DNS:service.test',
                '-keyout',str(key),'-out',str(cert),stdout=asyncio.subprocess.DEVNULL,stderr=asyncio.subprocess.DEVNULL)
            self.assertEqual(await process.wait(),0)
            ssl_server=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            ssl_server.load_cert_chain(cert,key)
            ssl_server.set_servername_callback(lambda sock,name,ctx:names.append(name))
            ssl_client=ssl.create_default_context(cafile=str(cert))
        body=bytes(range(256))*128
        seen=asyncio.Queue()
        async def endpoint(reader,writer):
            headers=await reader.readuntil(b'\r\n\r\n')
            data=await reader.readexactly(len(body))
            await seen.put((headers,data))
            writer.write(b'HTTP/1.1 207 Multi-Status\r\nContent-Length: '+str(len(body)).encode()+b'\r\nConnection: close\r\n\r\n'+data)
            await writer.drain()
            writer.close()
        server=await asyncio.start_server(endpoint,'127.0.0.1',0,ssl=ssl_server)
        self.servers.append(server)
        child,port=await self.bridge(server.sockets[0].getsockname()[1],'tcp')
        kwargs={'ssl':ssl_client,'server_hostname':'service.test'} if tls else {}
        reader,writer=await asyncio.open_connection('127.0.0.1',port,**kwargs)
        writer.write(b'PUT /arbitrary/path?item=42 HTTP/1.1\r\nHost: service.test\r\nContent-Length: '+str(len(body)).encode()+b'\r\n\r\n'+body)
        await writer.drain()
        response=await asyncio.wait_for(reader.read(),10)
        self.assertTrue(response.startswith(b'HTTP/1.1 207'))
        self.assertEqual(response.split(b'\r\n\r\n',1)[1],body)
        headers,data=await seen.get()
        self.assertIn(b'PUT /arbitrary/path?item=42 HTTP/1.1',headers)
        self.assertEqual(data,body)
        if tls:self.assertEqual(names,['service.test'])
        writer.close()
        await writer.wait_closed()
        await self.finish(child)

    async def test_generic_http_preserves_arbitrary_paths_methods_and_binary_bodies(self):
        await self.generic_http_roundtrip(False)

    @unittest.skipUnless(shutil.which('openssl'),'OpenSSL needed to generate a local test certificate')
    async def test_https_passthrough_preserves_tls_and_verifies_remote_certificate(self):
        await self.generic_http_roundtrip(True)

    async def test_http_streaming_headers_and_binary_body(self):
        received = asyncio.Event()
        release = asyncio.Event()
        data = bytes(range(256))*256
        async def endpoint(request):
            self.assertEqual(await request.read(), data)
            self.assertEqual(request.headers['Authorization'], 'Bearer example')
            response = web.StreamResponse(headers={'Content-Type':'text/event-stream'})
            await response.prepare(request)
            await response.write(b'data: first\n\n')
            received.set()
            await release.wait()
            await response.write(b'data: second\n\n')
            await response.write_eof()
            return response
        app = web.Application()
        app.router.add_post('/events', endpoint)
        runner = web.AppRunner(app)
        await runner.setup()
        site = web.TCPSite(runner,'127.0.0.1',0)
        await site.start()
        try:
            child, port = await self.bridge(site._server.sockets[0].getsockname()[1], 'tcp')
            async with aiohttp.ClientSession() as http:
                async with http.post(f'http://127.0.0.1:{port}/events',data=data,headers={'Authorization':'Bearer example'}) as response:
                    self.assertEqual(response.status,200)
                    await asyncio.wait_for(received.wait(),5)
                    self.assertEqual(await asyncio.wait_for(response.content.readexactly(13),5), b'data: first\n\n')
                    release.set()
                    self.assertEqual(await response.read(),b'data: second\n\n')
            await self.finish(child)
        finally:
            release.set()
            await runner.cleanup()

    async def test_busy_port_fails_before_login(self):
        target = await self.target(self.echo)
        child = await self.child('--port',target)
        await asyncio.wait_for(child.wait(),5)
        error = (await child.stderr.read()).decode()
        self.assertNotEqual(child.returncode,0)
        self.assertIn('port is already in use or reserved',error)
        self.assertIn('--port',error)
        self.assertEqual(self.gateway.terminals,[])

    async def test_unsupported_architecture_is_reported_immediately(self):
        tools = self.home/'tools'
        tools.mkdir()
        uname = tools/'uname'
        uname.write_text('#!/bin/sh\ncase "$1" in -s) echo Linux;; -m) echo aarch64;; esac\n')
        uname.chmod(0o755)
        child = await self.child('--port','0','--remote-port',22,'--benchmark-control')
        await asyncio.wait_for(child.wait(),5)
        self.assertNotEqual(child.returncode,0)
        error = (await child.stderr.read()).decode()
        self.assertIn('Requires Linux x86-64',error)
        self.assertNotIn('did not start',error)

    async def test_checksum_error_after_upload_is_immediate(self):
        tools = self.home/'tools'
        tools.mkdir()
        decoder = tools/'base64'
        decoder.write_text('#!/bin/sh\n/bin/cat >/dev/null\n')
        decoder.chmod(0o755)
        child = await self.child('--port','0','--remote-port',22,'--benchmark-control')
        await asyncio.wait_for(child.wait(),8)
        self.assertNotEqual(child.returncode,0)
        error = (await child.stderr.read()).decode()
        self.assertIn('Helper checksum mismatch',error)
        self.assertNotIn('did not start',error)

    async def test_full_bootstrap_command_is_not_echoed(self):
        self.gateway.capture = True
        child, port = await self.bridge(await self.target(self.echo))
        await self.roundtrip(port,b'quiet bootstrap')
        await self.finish(child)
        terminal = self.gateway.terminals[0]
        self.assertIn(b'umask 077',terminal.all_input)
        self.assertNotIn(b'umask 077',terminal.screen)

    async def test_execution_failure_after_upload_is_immediate(self):
        tools = self.home/'tools'
        tools.mkdir()
        chmod = tools/'chmod'
        chmod.write_text('#!/bin/sh\ncase "$2" in */.upload.*) /bin/chmod 600 "$2";; *) /bin/chmod "$@";; esac\n')
        chmod.chmod(0o755)
        child = await self.child('--port','0','--remote-port',22,'--benchmark-control')
        await asyncio.wait_for(child.wait(),8)
        self.assertNotEqual(child.returncode,0)
        error = (await child.stderr.read()).decode()
        self.assertIn('Helper cannot execute',error)
        self.assertIn('Permission denied',error)

    async def test_upload_progress_and_clean_cli_wording(self):
        child = await self.child('--port','0','--remote-port',await self.target(self.echo))
        output = await self.wait_ready(child, timeout=10)
        self.assertIn('Helper upload: 100%',output)
        self.assertIn('Verifying helper checksum',output)
        self.assertIn('Starting server helper',output)
        self.assertNotIn('Python',output)
        self.assertNotIn('uv needed',output)
        child.send_signal(signal.SIGINT)
        await asyncio.wait_for(child.wait(),5)
        self.assertEqual(child.returncode,0)

    async def test_guacamole_ack_without_remote_consumption_fails_at_exact_block(self):
        # Gateway accepts/ACKs one input blob, but never writes it to the PTY.
        # The client must not claim 100% or wait indefinitely for helper readiness.
        self.gateway.drop_upload_after = 12000
        child = await self.child('--port', '0', '--remote-port', 22,
                                 '--connect-timeout', '2', '--benchmark-control')
        await asyncio.wait_for(child.wait(), 10)
        self.assertNotEqual(child.returncode, 0)
        error = (await child.stderr.read()).decode()
        self.assertIn('Remote shell did not acknowledge helper upload block', error)
        self.assertGreater(self.gateway.terminals[0].dropped_upload_bytes, 0)

    async def test_remote_decoder_stderr_reaches_client(self):
        tools = self.home/'tools'
        tools.mkdir()
        decoder = tools/'base64'
        decoder.write_text('#!/bin/sh\necho synthetic-decoder-failure >&2\nexit 2\n')
        decoder.chmod(0o755)
        child = await self.child('--port','0','--remote-port',22,'--connect-timeout','3','--benchmark-control')
        await asyncio.wait_for(child.wait(),10)
        self.assertNotEqual(child.returncode,0)
        error=(await child.stderr.read()).decode()
        self.assertIn('synthetic-decoder-failure',error)
        self.assertIn('decode failed',error)

    async def test_stalled_upload_completion_reports_its_stage(self):
        tools = self.home/'tools'
        tools.mkdir()
        head = tools/'head'
        head.write_text('#!/bin/sh\nexec /bin/cat >/dev/null\n')
        head.chmod(0o755)
        child = await self.child('--port','0','--remote-port',22,'--connect-timeout','2','--benchmark-control')
        await asyncio.wait_for(child.wait(),8)
        self.assertNotEqual(child.returncode,0)
        self.assertIn('waiting for remote upload block acknowledgement',(await child.stderr.read()).decode())

    async def test_gateway_disconnect_ends_client_and_pty_hangup_releases_reverse_port(self):
        target = await self.target(self.echo)
        remote = await self.free_port()
        child, _ = await self.reverse_bridge(target, remote)
        await self.roundtrip(remote, b'before disconnect')
        await self.gateway.ws.close()
        self.assertNotEqual(await asyncio.wait_for(child.wait(), 5), 0)
        # A gateway can keep its PTY open after losing the WebSocket. Close it
        # explicitly and prove that the helper exits without fixture teardown.
        terminal = self.gateway.terminals[0]
        terminal.hangup()
        await asyncio.wait_for(terminal.proc.wait(), 5)
        async with await asyncio.start_server(self.echo, '127.0.0.1', remote):
            pass

    @unittest.skipUnless(shutil.which('ssh'),'OpenSSH client required')
    async def test_real_ssh_match_shows_progress_with_redirected_stdio(self):
        import fcntl
        import pty
        import termios
        target = await self.target(self.echo)
        port = await self.free_port()
        config = self.home/'ssh-config'
        hook = f'{BINARY} ssh {self.url} --user test --no-keyring --startup-delay 0 --port {port} --remote-port {target}'
        config.write_text(f'Host hook-test\n    HostName 127.0.0.1\n    Port {port}\nMatch originalhost hook-test exec "{hook}"\nMatch all\n')
        master, slave = pty.openpty()
        def session():
            os.setsid()
            fcntl.ioctl(slave,termios.TIOCSCTTY,0)
        output = bytearray()
        process = None
        try:
            process = await asyncio.create_subprocess_exec('ssh','-F',str(config),'-G','hook-test',stdin=asyncio.subprocess.DEVNULL,stdout=asyncio.subprocess.DEVNULL,stderr=asyncio.subprocess.DEVNULL,env=self.env(),pass_fds=(slave,),preexec_fn=session)
            self.children.append(process)
            os.close(slave)
            slave = None
            os.set_blocking(master,False)
            async def drain():
                while process.returncode is None:
                    with contextlib.suppress(BlockingIOError,OSError):
                        output.extend(os.read(master,65536))
                    await asyncio.sleep(.02)
                with contextlib.suppress(BlockingIOError,OSError):
                    output.extend(os.read(master,65536))
            await asyncio.wait_for(drain(),20)
            await process.wait()
            self.assertEqual(process.returncode,0,output.decode(errors='replace'))
            self.assertIn(b'Checking server helper',output)
            self.assertIn(b'100%',output)
            self.assertIn(b'Bridge ready on',output)
        finally:
            await self.stop_bridge(port)
            os.close(master)
            if slave is not None:
                os.close(slave)

    async def free_port(self, host='127.0.0.1'):
        server=await asyncio.start_server(lambda r,w:w.close(),host,0)
        port=server.sockets[0].getsockname()[1]
        server.close();await server.wait_closed()
        return port

    async def reverse_bridge(self, target, remote_port, *extra, background=False):
        child=await self.child('--reverse','--port',target,'--remote-port',remote_port,*extra,
                               mode='tcp',foreground=not background)
        return child, await self.result(child) if background else await self.wait_ready(child)

    async def stop_reverse(self, remote_port, *flags):
        return await self.cli('stop', '--reverse', '--remote-port', remote_port, *flags)

    async def test_reverse_binary_channels_and_forward_bridge_chaining(self):
        target=await self.target(self.echo)
        remote=await self.free_port()
        reverse,_=await self.reverse_bridge(target,remote)
        payload=bytes(range(256))*4096+b'\x1b]482203;\x07'
        await asyncio.gather(*(self.roundtrip(remote,payload) for _ in range(3)))
        # Another helper on this same machine can reach the reverse loopback listener.
        forward,local=await self.bridge(remote,'tcp')
        await self.roundtrip(local,b'forward helper -> reverse helper -> local service')
        await self.finish(forward)
        await self.stop_reverse(remote)
        await asyncio.wait_for(reverse.wait(),10)
        self.assertEqual(reverse.returncode,0,(await reverse.stderr.read()).decode())
        with self.assertRaises(OSError):await asyncio.open_connection('127.0.0.1',remote)

    async def test_reverse_background_reuse_status_stop_and_forward_coexist(self):
        target=await self.target(self.echo)
        remote=await self.free_port()
        _,output=await self.reverse_bridge(target,remote,background=True)
        self.assertIn(f'Bridge ready on 127.0.0.1:{remote}',output)
        _,output=await self.reverse_bridge(target,remote,background=True)
        self.assertIn('already running',output)
        _,output=await self.reverse_bridge(target,remote,'--status',background=True)
        self.assertIn(f'Bridge running on 127.0.0.1:{remote}',output)
        records=list((self.home/'data'/'guac-bridge').glob('reverse-tcp-*.json'))
        self.assertEqual(len(records),1)
        self.assertTrue(json.loads(records[0].read_text())['reverse'])
        self.assertIn('Reverse TCP', await self.cli('list'))
        # Stopping normal forwards by client port must not stop a reverse bridge.
        await self.stop_bridge(target)
        await self.roundtrip(remote,b'still reverse')
        await self.stop_reverse(remote)
        async def closed():
            while True:
                try:r,w=await asyncio.open_connection('127.0.0.1',remote)
                except OSError:return
                w.close();await w.wait_closed();await asyncio.sleep(.05)
        await asyncio.wait_for(closed(),5)

    async def test_reverse_same_port_distinct_addresses_stop_independently(self):
        target=await self.target(self.echo)
        remote=await self.free_port()
        try:
            for host in ['127.0.0.1','127.0.0.2']:
                await self.reverse_bridge(target,remote,'--remote-host',host,background=True)
            records=list((self.home/'data'/'guac-bridge').glob('reverse-tcp-*.json'))
            self.assertEqual(len(records),2)
            await self.stop_reverse(remote, '--remote-host', '127.0.0.2')
            await self.roundtrip(remote,b'other remote listener remains alive')
            with self.assertRaises(OSError):await asyncio.open_connection('127.0.0.2',remote)
        finally:await self.stop_reverse(remote)

    async def test_reverse_bind_failure_and_local_service_recovery(self):
        target=await self.free_port()
        occupied=await self.target(self.echo)
        child=await self.child('--reverse','--port',target,'--remote-port',occupied,mode='tcp')
        output,error=await asyncio.wait_for(child.communicate(),20)
        self.assertNotEqual(child.returncode,0)
        self.assertNotIn(b'Bridge ready',output+error)
        remote=await self.free_port()
        child,_=await self.reverse_bridge(target,remote)
        r,w=await asyncio.open_connection('127.0.0.1',remote)
        with contextlib.suppress(ConnectionResetError):
            self.assertEqual(await asyncio.wait_for(r.read(),5),b'')
        w.close()
        with contextlib.suppress(OSError):await w.wait_closed()
        async def echo(r,w):
            w.write(await r.read());await w.drain();w.close()
        server=await asyncio.start_server(echo,'127.0.0.1',target)
        self.servers.append(server)
        await self.roundtrip(remote,b'local service started later')
        await self.stop_reverse(remote)
        await asyncio.wait_for(child.wait(),10)

    async def test_reverse_ipv6_and_wildcard_listeners(self):
        target=await self.target(self.echo)
        for host,connect in [('0.0.0.0','127.0.0.2'),('::1','::1')]:
            try:remote=await self.free_port(connect)
            except OSError:continue
            child,_=await self.reverse_bridge(target,remote,'--remote-host',host)
            r,w=await asyncio.open_connection(connect,remote)
            w.write(b'reverse address');await w.drain();w.write_eof()
            self.assertEqual(await asyncio.wait_for(r.read(),5),b'reverse address')
            w.close();await w.wait_closed()
            await self.stop_reverse(remote)
            await asyncio.wait_for(child.wait(),10)

    async def test_listener_addresses_and_remote_host_alias(self):
        import socket
        hosts=['0.0.0.0','127.0.0.2','::1']
        for host in hosts:
            if host=='::1':
                probe=socket.socket(socket.AF_INET6)
                try:
                    probe.bind(('::1',0))
                except OSError:
                    continue
                finally:
                    probe.close()
            remote_host='::1' if host=='::1' else '127.0.0.1'
            target=await self.target(self.echo,remote_host)
            flag='--target-host' if host=='127.0.0.2' else '--remote-host'
            child,port=await self.bridge(target,'tcp','--host',host,flag,remote_host)
            reader,writer=await asyncio.open_connection('127.0.0.2' if host=='0.0.0.0' else host,port)
            writer.write(b'address-specific traffic')
            await writer.drain()
            writer.write_eof()
            self.assertEqual(await asyncio.wait_for(reader.read(),10),b'address-specific traffic')
            writer.close();await writer.wait_closed()
            child.stdin.write(b'quit\n');await child.stdin.drain()
            await asyncio.wait_for(child.wait(),10)
            self.assertEqual(child.returncode,0,(await child.stderr.read()).decode())

    async def test_managed_addresses_share_port_with_independent_status_and_stop(self):
        target=await self.target(self.echo)
        port = await self.free_port()
        async def command(host, *flags):
            return await self.managed('--host', host, '--port', port, '--remote-port', target,
                                      *flags, mode='tcp')
        try:
            for host in ['127.0.0.1','127.0.0.2']:
                self.assertIn(f'Bridge ready on {host}:{port}',await command(host))
                self.assertIn('already running',await command(host))
                self.assertIn(f'Bridge running on {host}:{port}',await command(host,'--status'))
            records=list((self.home/'data'/'guac-bridge').glob('tcp-*.json'))
            states=[json.loads(p.read_text()) for p in records]
            self.assertEqual({s['host'] for s in states},{'127.0.0.1','127.0.0.2'})
            self.assertEqual(len({s['pid'] for s in states}),2)
            self.assertIn(f'tcp://127.0.0.2:{port}', await self.cli('list'))
            # Management sockets stay on loopback even when service binding changes.
            for state in states:
                with self.assertRaises(OSError):
                    await asyncio.wait_for(asyncio.open_connection('127.0.0.2',state['control']),2)
            await self.stop_bridge(port,host='127.0.0.2')
            with self.assertRaises(OSError): await asyncio.open_connection('127.0.0.2',port)
            await self.roundtrip(port,b'other listener remains usable')
        finally:
            await self.stop_bridge(port)

    async def test_rdp_negotiation_and_binary_data_pass_through_without_inner_ssh(self):
        from rdp_fixture import verify_rdp_passthrough
        child = None
        async def start(target):
            nonlocal child
            child, port = await self.bridge(target, 'rdp')
            return port
        await verify_rdp_passthrough(self, start)
        await self.finish(child)

    async def test_generic_tcp_preserves_binary_data_and_half_close(self):
        child, port = await self.bridge(await self.target(self.echo), 'tcp')
        await self.roundtrip(port, bytes(range(256)) * 2048)
        await self.finish(child)

    async def test_tcp_single_port_forms_reuse_the_same_bridge(self):
        port = await self.free_port()
        async def command(*flags):
            return await self.managed(*flags, mode='tcp')
        try:
            self.assertIn('Bridge ready', await command('--port',port))
            registration = self.home/'data'/'guac-bridge'/f'tcp-{port}.json'
            original = json.loads(registration.read_text())
            self.assertEqual(original['target'],f'127.0.0.1:{port}')
            self.assertIn('already running',await command('--remote-port',port))
            self.assertEqual(json.loads(registration.read_text())['pid'],original['pid'])
            self.assertIn('Bridge running',await command('--status','--remote-port',port))
            self.assertEqual(len(self.gateway.terminals),1)
        finally:
            await self.stop_bridge(port)

    async def test_root_stop_all_stops_multiple_presets(self):
        children=[]
        for mode in ['ssh','rdp','tcp']:
            child, port = await self.foreground_bridge(await self.target(self.echo), mode)
            children.append(child)
            await self.roundtrip(port,b'root-level stop all')
        self.assertEqual(len(list((self.home/'data'/'guac-bridge').glob('*.json'))),3)
        self.assertIn('All bridges stopped',await self.stop_bridge(all=True))
        for child in children:
            await asyncio.wait_for(child.wait(),10)
            self.assertEqual(child.returncode,0,(await child.stderr.read()).decode())
        # Repeating stop-all is harmless and needs no gateway login.
        self.assertIn('All bridges stopped',await self.stop_bridge(all=True))

    async def test_multiple_ssh_bridges_can_be_stopped_independently(self):
        ports=[]
        try:
            for _ in range(2):
                target=await self.target(self.echo)
                port = await self.free_port()
                ports.append(port)
                await self.managed('--port', port, '--remote-port', target)
                await self.roundtrip(port,b'independent SSH preset')
            directory=self.home/'data'/'guac-bridge'
            states=[json.loads((directory/f'ssh-{p}.json').read_text()) for p in ports]
            self.assertNotEqual(states[0]['pid'],states[1]['pid'])
            self.assertNotEqual(states[0]['instance'],states[1]['instance'])
            await self.stop_bridge(ports[0])
            await self.roundtrip(ports[1],b'second SSH bridge still running')
            await self.managed('--port', ports[1], '--status')
        finally:
            for port in ports:
                if (self.home/'data'/'guac-bridge'/f'ssh-{port}.json').exists():
                    await self.stop_bridge(port)

    async def test_managed_start_reuse_status_and_stop(self):
        target = await self.target(self.echo)
        port = await self.free_port()

        async def command(*flags, expected=0):
            return await self.managed(
                '--port', port, '--remote-port', target, '--upload-batch-size', 12288,
                *flags, expected=expected,
            )

        try:
            startup = await command()
            self.assertIn('Bridge ready', startup)
            self.assertIn(f'v{VERSION}', startup)
            self.assertNotIn('remote confirmed', startup)
            encoded_size = ((AGENT.stat().st_size + 2) // 3) * 4
            self.assertEqual(self.gateway.upload_ack_count, (encoded_size + 12287) // 12288)
            await self.roundtrip(port, b'managed')
            self.assertIn('already running', await command(
                '--max-connections', 8, '--connect-timeout', 30, '--window', 4,
                '--frame-size', 65536, '--input-window', 8,
            ))
            for option, value in [
                ('--window', 2), ('--frame-size', 8192), ('--input-window', 4),
                ('--max-connections', 1), ('--connect-timeout', 5),
            ]:
                with self.subTest(option=option):
                    self.assertIn('different settings', await command(option, value, expected=1))
            # A registration from an older client cannot prove which limits are
            # active. It must remain available for status and authenticated stop.
            record = self.home / 'data' / 'guac-bridge' / f'ssh-{port}.json'
            state = json.loads(record.read_text())
            state['identity'] = 'previous-format'
            record.write_text(json.dumps(state))
            self.assertIn('different settings', await command(expected=1))
            self.assertEqual(len(self.gateway.terminals), 1)
            self.assertIn('Bridge running', await command('--status'))
        finally:
            await self.stop_bridge(port)

    async def test_stop_releases_port_before_gateway_acknowledges_shutdown(self):
        port = await self.free_port()
        target = await self.target(self.echo)
        try:
            for expected in ['Bridge ready', 'already running']:
                text = await self.managed('--port', port, '--remote-port', target, mode='rdp')
                self.assertIn(expected, text)
            self.gateway.hold_input_acks = True
            await self.stop_bridge(port)
            # Rebinding immediately is the contract. Retrying here would hide a race.
            async with await asyncio.start_server(self.echo, '127.0.0.1', port):
                pass
        finally:
            if (self.home / 'data' / 'guac-bridge' / f'rdp-{port}.json').exists():
                await self.stop_bridge(port)
