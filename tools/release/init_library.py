#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Build Oscairn Matriarch's init library: an Oscairn library archive holding one sound, "Init" —
the plugin with every parameter at its default.

    init_library.py <built.clap> <out.olib>

Deterministic archive using only the Python standard library.
"""
import ctypes
import hashlib
import io
import json
import os
import subprocess
import sys
import zipfile

REPO = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..'))
PLUGIN_ID = 'org.oscairn.matriarch'
LIBRARY_ID = 'org.oscairn.matriarch.init'
SOUND_NAME = 'Init'
SOUND_ID = hashlib.sha256(b'sound\0matriarch-init\0Init').hexdigest()[:16]
EPOCH = (1980, 1, 1, 0, 0, 0)


def compact(doc):
    return json.dumps(doc, separators=(',', ':'), ensure_ascii=False, allow_nan=False)


def sha256(data):
    return hashlib.sha256(data).hexdigest()


class _Version(ctypes.Structure):
    _fields_ = [('major', ctypes.c_uint32), ('minor', ctypes.c_uint32), ('revision', ctypes.c_uint32)]


class _Entry(ctypes.Structure):
    _fields_ = [('version', _Version), ('init', ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_char_p)),
                ('deinit', ctypes.CFUNCTYPE(None)), ('get_factory', ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_char_p))]


class _Descriptor(ctypes.Structure):
    _fields_ = [('clap_version', _Version)] + [(k, ctypes.c_char_p) for k in (
        'id', 'name', 'vendor', 'url', 'manual_url', 'support_url', 'version', 'description')]


class _PortInfo(ctypes.Structure):
    _fields_ = [('id', ctypes.c_uint32), ('name', ctypes.c_char * 256), ('flags', ctypes.c_uint32),
                ('channel_count', ctypes.c_uint32), ('port_type', ctypes.c_char_p), ('in_place_pair', ctypes.c_uint32)]


_HOST_EXT = ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p)
_HOST_CALL = ctypes.CFUNCTYPE(None, ctypes.c_void_p)
_WRITE = ctypes.CFUNCTYPE(ctypes.c_int64, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint64)


class _Host(ctypes.Structure):
    _fields_ = [('version', _Version), ('host_data', ctypes.c_void_p)] + [(k, ctypes.c_char_p) for k in (
        'name', 'vendor', 'url', 'version_')] + [('get_extension', _HOST_EXT)] + [(k, _HOST_CALL) for k in (
        'request_restart', 'request_process', 'request_callback')]


class _OStream(ctypes.Structure):
    _fields_ = [('ctx', ctypes.c_void_p), ('write', _WRITE)]


def read_build(clap, plugin_id):
    lib = ctypes.CDLL(os.path.abspath(clap), mode=ctypes.RTLD_LOCAL)
    entry = _Entry.in_dll(lib, 'clap_entry')
    if not entry.init(os.path.abspath(clap).encode()):
        sys.exit(f'init_library.py: {clap}: clap_entry.init failed')
    host_ext, host_call = _HOST_EXT(lambda h, i: None), _HOST_CALL(lambda h: None)
    host = _Host(_Version(1, 2, 0), None, b'init-library', b'', b'', b'0', host_ext, host_call, host_call, host_call)
    try:
        factory = entry.get_factory(b'clap.plugin-factory')
        create = ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p)(
            ctypes.cast(factory, ctypes.POINTER(ctypes.c_void_p))[2])
        plugin = create(factory, ctypes.addressof(host), plugin_id.encode())
        if not plugin:
            sys.exit(f'init_library.py: {clap} has no plugin {plugin_id}')
        pf = ctypes.cast(plugin, ctypes.POINTER(ctypes.c_void_p))
        get_ext = ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p)(pf[10])
        try:
            if not ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_void_p)(pf[2])(plugin):
                sys.exit(f'init_library.py: {plugin_id}: init failed')
            version = ctypes.cast(pf[0], ctypes.POINTER(_Descriptor)).contents.version.decode()
            ext = get_ext(plugin, b'clap.audio-ports')
            if not ext:
                sys.exit(f'init_library.py: {plugin_id} has no audio ports')
            fn = ctypes.cast(ext, ctypes.POINTER(ctypes.c_void_p))
            count = ctypes.CFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p, ctypes.c_bool)(fn[0])(plugin, False)
            get = ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_bool, ctypes.POINTER(_PortInfo))(fn[1])
            outputs = []
            for i in range(count):
                info = _PortInfo()
                if not get(plugin, i, False, ctypes.byref(info)):
                    sys.exit(f'init_library.py: audio output {i} cannot be read')
                outputs.append({'id': info.id, 'channels': info.channel_count, 'flags': info.flags})
            state_ext = get_ext(plugin, b'clap.state')
            if not state_ext:
                sys.exit(f'init_library.py: {plugin_id} has no state')
            save = ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.POINTER(_OStream))(
                ctypes.cast(state_ext, ctypes.POINTER(ctypes.c_void_p))[0])
            out = bytearray()

            @_WRITE
            def write(stream, buffer, size):
                out.extend(ctypes.string_at(buffer, size))
                return size
            if not save(plugin, ctypes.byref(_OStream(None, write))):
                sys.exit(f'init_library.py: {plugin_id}: state.save failed')
            return version, outputs, bytes(out)
        finally:
            _HOST_CALL(pf[3])(plugin)
    finally:
        entry.deinit()


def build(clap):
    version, outputs, state = read_build(clap, PLUGIN_ID)
    item_id = SOUND_ID
    revision = subprocess.run(('git', '-C', REPO, 'rev-parse', 'HEAD'), capture_output=True, text=True, check=True).stdout.strip()
    node_files = {
        'snapshot': b'pool 1\n1 "Init"\n0\n0\n0\n0\n0\n0\n0\n0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 \n',
        '0/snapshot': b'state 1\n',
        '0/state/plugin.id': PLUGIN_ID.encode(),
        '0/state/state.clap': state,
    }
    node = {'key': 'node-1', 'name': SOUND_NAME,
            'plugin': {'format': 'clap', 'id': PLUGIN_ID, 'version': version, 'pathHint': 'oscairn-matriarch.clap'},
            'engine': 'node-1', 'inputs': [], 'outputs': outputs, 'noteInputs': 1, 'noteOutputs': 0, 'assets': [],
            'enabled': True, 'sound': None}
    doc = {'format': 'oscairn.sound', 'version': 9,
           'info': {'id': item_id, 'name': SOUND_NAME,
                    'description': 'Oscairn Matriarch at its defaults: 4-voice paraphonic analog synth with dual ladder filters and stereo BBD delay.',
                    'tags': [PLUGIN_ID], 'color': '', 'revision': sha256(f'{item_id}\0revision'.encode())[:16],
                    'parent': '', 'hash': '', 'origin': None},
           'libraries': [], 'dependencies': {'items': []}, 'nodes': [node], 'wires': [], 'part': {'chain': ['node-1'], 'splits': []},
           'mappings': [], 'controls': [], 'assignments': [], 'lock': {'plugins': []}}
    summary = compact({**doc, 'info': None}).replace(',"info":null', ',"info":', 1) + '\n\n'
    summary += ''.join(f'{p} {sha256(d)}\n' for p, d in sorted((f'node-1/{p}', d) for p, d in node_files.items()))
    doc['info']['hash'] = sha256(summary.encode())

    folder = f'Sounds/{SOUND_NAME} {item_id}.osound'
    files = {f'{folder}/nodes/node-1/{p}': d for p, d in sorted(node_files.items())}
    files[f'{folder}/sound.json'] = (compact(doc) + '\n').encode()
    manifest = {'format': 'oscairn.library', 'version': 3, 'id': LIBRARY_ID, 'name': 'Matriarch Init',
                'kind': 'library', 'license': 'AGPL-3.0-or-later',
                'source': {'url': 'https://github.com/oscairn/matriarch', 'revision': revision},
                'items': [{'kind': 'sound', 'id': item_id, 'name': SOUND_NAME, 'path': folder}],
                'plugins': [], 'files': {p: sha256(d) for p, d in files.items()}}
    return {'library.json': (compact(manifest) + '\n').encode(), **files}


def archive(files):
    out = io.BytesIO()
    with zipfile.ZipFile(out, 'w', zipfile.ZIP_DEFLATED) as z:
        for name, data in files.items():
            entry = zipfile.ZipInfo(name, EPOCH)
            entry.create_system = 3
            entry.external_attr = (0o100644 if name.startswith('Sounds/') else 0o600) << 16
            z.writestr(entry, data, zipfile.ZIP_DEFLATED)
    return out.getvalue()


def main():
    if len(sys.argv) != 3:
        sys.exit('usage: init_library.py <built.clap> <out.olib>')
    clap, out = sys.argv[1:]
    data = archive(build(clap))
    assert data == archive(build(clap)), 'two builds of the archive differ'
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        manifest = json.loads(z.read('library.json'))
        assert manifest['id'] == LIBRARY_ID
        assert set(manifest['files']) == set(z.namelist()) - {'library.json'}
        for name, digest in manifest['files'].items():
            assert sha256(z.read(name)) == digest, f'{name}: hash differs from the manifest'
    with open(out, 'wb') as f:
        f.write(data)
    print(f'init_library.py: wrote {out} ({len(data)} bytes, sha256 {sha256(data)})')


if __name__ == '__main__':
    main()
