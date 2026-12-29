"""Exercise the installed Linux pair in a private dbus-run-session and Xvfb."""
import asyncio
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile

import dbus
import dbus.service
from dbus.mainloop.glib import DBusGMainLoop
from gi.repository import GLib

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'native'))
from gateway import Gateway


class Watcher(dbus.service.Object):
    """Stand in for the desktop panel. The tray and its D-Bus menu are real."""
    def __init__(self, bus):
        name = dbus.service.BusName('org.kde.StatusNotifierWatcher', bus, do_not_queue=True)
        super().__init__(name, '/StatusNotifierWatcher')
        self.items = []

    @dbus.service.method('org.kde.StatusNotifierWatcher', in_signature='s', out_signature='')
    def RegisterStatusNotifierItem(self, name):
        self.items.append(str(name))


async def wait_for(predicate, message):
    context = GLib.MainContext.default()
    last_error = None
    for _ in range(300):
        while context.pending():
            context.iteration(False)
        try:
            if predicate():
                return
        except subprocess.CalledProcessError as error:
            # A window can disappear between XQueryTree and XGetGeometry.
            # Only a successful subsequent query can prove it closed.
            if error.cmd[0] != 'xwininfo' or not any(
                code in error.output for code in (b'Bad Window', b'Bad Drawable')
            ):
                raise
            last_error = error
        await asyncio.sleep(.1)
    raise AssertionError(message) from last_error


def windows():
    tree = subprocess.check_output(['xwininfo', '-root', '-tree'], stderr=subprocess.STDOUT)
    return tree.count(b'Guac Bridge ')


def click(bus, name, label):
    item = bus.get_object(name, '/StatusNotifierItem')
    properties = dbus.Interface(item, 'org.freedesktop.DBus.Properties')
    values = properties.GetAll('org.kde.StatusNotifierItem', byte_arrays=True)
    assert values['Status'] == 'Active' and values['IconPixmap']
    menu = dbus.Interface(bus.get_object(name, values['Menu']), 'com.canonical.dbusmenu')
    _, layout = menu.GetLayout(0, -1, [])
    ids = {fields['label']: key for key, fields, _ in layout[2] if fields.get('label')}
    assert {'Open bridge manager', 'Stop All…', 'Exit tray (keep bridges running)'} <= ids.keys()
    menu.Event(ids[label], 'clicked', dbus.Int32(0, variant_level=1), 0)


async def check(client, home):
    DBusGMainLoop(set_as_default=True)
    bus = dbus.SessionBus()
    watcher = Watcher(bus)
    env = dict(os.environ, HOME=str(home), XDG_DATA_HOME=str(home / 'data'),
               XDG_RUNTIME_DIR=str(home), XDG_CACHE_HOME=str(home / 'cache'),
               NO_PROXY='127.0.0.1,localhost', GUAC_BRIDGE_PASSWORD='test')

    async def run(*args):
        process = await asyncio.create_subprocess_exec(
            client, *args, env=env, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.STDOUT)
        output, _ = await asyncio.wait_for(process.communicate(), 45)
        assert process.returncode == 0, output
        return output

    gateway = Gateway(home)
    url = await gateway.start()
    try:
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = str(sock.getsockname()[1])
        start = ['ssh', url, '--user', 'test', '--no-keyring', '--port', port, '--startup-delay', '0']
        assert b'Bridge ready' in await run(*start)
        await wait_for(lambda: watcher.items, 'Tray did not register on bridge startup')
        assert not windows(), 'Automatic startup opened a window'
        item = watcher.items[0]
        click(bus, item, 'Open bridge manager')
        await wait_for(lambda: windows() == 1, 'Manager did not open')
        await run('ui')
        assert watcher.items == [item] and windows() == 1, 'Duplicate tray or manager'
        click(bus, item, 'Exit tray (keep bridges running)')
        await wait_for(lambda: not bus.name_has_owner(item) and not windows(), 'Tray did not exit')

        assert b'already running' in await run(*start)
        await wait_for(lambda: len(watcher.items) == 2, 'Reuse did not restore the tray')
        assert not windows(), 'Reuse opened a window'
        click(bus, watcher.items[1], 'Stop All…')
        await wait_for(lambda: windows() == 1, 'Stop All did not raise the manager')
        assert b'Bridge running' in await run('ssh', '--status', '--port', port), \
            'Stop All disconnected a bridge before confirmation'
    finally:
        try:
            await run('prepare-update')
        finally:
            await gateway.close()
            for log in home.rglob('manager.log'):
                print(log.read_text(errors='replace'), end='')
    await wait_for(lambda: not bus.name_has_owner(watcher.items[-1]) and not windows(),
                   'Update left the manager running')
    print('Installed tray startup, menu, exit, reuse, Stop All and update passed.')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as directory:
        asyncio.run(check(sys.argv[1], Path(directory)))
