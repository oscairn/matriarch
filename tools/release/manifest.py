#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Assemble release assets in <distdir>:
  - licenses/ and licenses.tar.gz (from LICENSE_FILES and SDK_LICENSE_FILES)
  - layouts.zip (deterministic zip of Layouts/, paths relative to Layouts/)
  - oscairn-release.json (oscairn.plugin-release v1 manifest)

    manifest.py <tag> <distdir> <sdk-checkout> [outfile]

Default outfile is <distdir>/oscairn-release.json.
"""
import datetime
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import zipfile

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from release_conf import REPO, conf, sha256
from version import descriptor

EPOCH = (1980, 1, 1, 0, 0, 0)
PLATFORMS = {'linux-arm64', 'linux-x86_64', 'macos-arm64', 'macos-x86_64', 'windows-x86_64'}


def git(*args):
    return subprocess.run(
        ('git', '-C', REPO) + args,
        capture_output=True,
        text=True,
        check=True,
    ).stdout.strip()


def pack_layouts(dist):
    """Zip Layouts/ deterministically as <dist>/layouts.zip with paths relative to Layouts/."""
    root = os.path.join(REPO, 'Layouts')
    if not os.path.isdir(root):
        return None
    entries = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if not d.startswith('.'))
        for name in sorted(filenames):
            if name.startswith('.'):
                continue
            full = os.path.join(dirpath, name)
            if os.path.islink(full) or not os.path.isfile(full):
                continue
            rel = os.path.relpath(full, root).replace(os.sep, '/')
            entries.append((rel, full))
    entries.sort(key=lambda item: item[0])
    if not entries:
        return None
    out = os.path.join(dist, 'layouts.zip')
    with zipfile.ZipFile(out, 'w', zipfile.ZIP_DEFLATED) as z:
        for arcname, full in entries:
            info = zipfile.ZipInfo(arcname, EPOCH)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.create_system = 3
            info.external_attr = 0o100644 << 16
            with open(full, 'rb') as f:
                z.writestr(info, f.read())
    return {
        'file': 'layouts.zip',
        'sha256': sha256(out),
        'size': os.path.getsize(out),
    }


def write_licenses(dist, c, sdk):
    """Copy repo + SDK licence files into <dist>/licenses/ and pack <dist>/licenses.tar.gz."""
    files = [(os.path.join(REPO, p), n) for p, n in (x.split('=', 1) for x in c['LICENSE_FILES'].split())]
    if c.get('SDK_LICENSE_FILES'):
        files += [(os.path.join(sdk, p), n) for p, n in (x.split('=', 1) for x in c['SDK_LICENSE_FILES'].split())]
    lic_dir = os.path.join(dist, 'licenses')
    if os.path.exists(lic_dir):
        shutil.rmtree(lic_dir)
    os.makedirs(lic_dir, exist_ok=True)
    for src, name in files:
        if not os.path.isfile(src):
            sys.exit(f'manifest.py: licence file {src} not found')
        shutil.copyfile(src, os.path.join(lic_dir, name))
    tar_path = os.path.join(dist, 'licenses.tar.gz')
    with tarfile.open(tar_path, 'w:gz') as t:
        for _, name in sorted(files, key=lambda item: item[1]):
            t.add(os.path.join(lic_dir, name), arcname=f'licenses/{name}')
    return [{'file': 'licenses/' + name, 'sha256': sha256(os.path.join(lic_dir, name))} for _, name in files]


def clap_version(sdk):
    sdk_lib = os.path.join(sdk, 'sdk', 'rust', 'oscairn-plugin', 'src', 'lib.rs')
    with open(sdk_lib, encoding='utf-8') as f:
        text = f.read()
    m = re.search(
        r'CLAP_VERSION\b[^=]*=\s*[^\{]*\{\s*major:\s*(\d+),\s*minor:\s*(\d+),\s*revision:\s*(\d+)',
        text,
    )
    if not m:
        sys.exit(f'manifest.py: could not read CLAP_VERSION from {sdk_lib}')
    return f'{m.group(1)}.{m.group(2)}.{m.group(3)}'


def main():
    args = sys.argv[1:]
    if len(args) not in (3, 4):
        sys.exit('usage: manifest.py <tag> <distdir> <sdk-checkout> [outfile]')
    tag, dist, sdk = args[0], args[1], args[2]
    out = args[3] if len(args) == 4 else os.path.join(dist, 'oscairn-release.json')
    c = conf()

    m = re.fullmatch(re.escape(c.get('TAG_PREFIX', '')) + r'v([0-9]+\.[0-9]+\.[0-9]+)', tag)
    if not m:
        sys.exit(f"manifest.py: tag {tag!r} is not {c.get('TAG_PREFIX', '')}vX.Y.Z")
    version = m.group(1)

    plugin = descriptor()
    if plugin['version'] != version:
        sys.exit(
            f"manifest.py: tag {tag} says {version} but the plugin "
            f"({c['PLUGIN_VERSION_FILE']}) reports {plugin['version']}"
        )

    builds = []
    for name in sorted(os.listdir(dist)):
        bm = re.fullmatch(re.escape(c['NAME']) + r'-([a-z0-9_]+-[a-z0-9_]+)\.clap', name)
        if not bm:
            continue
        platform = bm.group(1)
        if platform not in PLATFORMS:
            sys.exit(
                f'manifest.py: {name}: platform {platform!r} is not in the accepted set '
                f'({", ".join(sorted(PLATFORMS))})'
            )
        path = os.path.join(dist, name)
        builds.append({
            'platform': platform,
            'file': name,
            'sha256': sha256(path),
            'size': os.path.getsize(path),
        })
    if not builds:
        sys.exit(f"manifest.py: no {c['NAME']}-<platform>.clap found in {dist}")

    license_files = write_licenses(dist, c, sdk)

    revision = git('rev-parse', 'HEAD')
    if not re.fullmatch(r'[0-9a-f]{40}', revision):
        sys.exit(f'manifest.py: HEAD is not a full commit hash: {revision!r}')

    plugin_row = {
        'format': 'clap',
        'id': plugin['id'],
        'version': plugin['version'],
        'name': plugin['name'],
        'kind': c['PLUGIN_KIND'],
    }
    if c.get('OPENS_STATE_FROM'):
        claim_id, _, oldest = c['OPENS_STATE_FROM'].partition(' ')
        if claim_id != plugin['id']:
            sys.exit(f"manifest.py: OPENS_STATE_FROM names {claim_id!r}, the plugin is {plugin['id']!r}")
        plugin_row['opensStateFrom'] = oldest
        if c.get('SOUND_CHANGES'):
            plugin_row['soundChanges'] = c['SOUND_CHANGES']
    elif c.get('SOUND_CHANGES'):
        sys.exit('manifest.py: SOUND_CHANGES without OPENS_STATE_FROM')

    manifest = {
        'format': 'oscairn.plugin-release',
        'version': 1,
        'package': {
            'id': c['PACKAGE_ID'],
            'version': version,
            'name': c['PACKAGE_NAME'],
            'summary': c['PACKAGE_SUMMARY'],
        },
        'plugins': [plugin_row],
        'builds': builds,
        'source': {'url': c['SOURCE_URL'], 'revision': revision, 'tag': tag},
        'license': c['LICENSE'],
        'licenseFiles': license_files,
        'clap': clap_version(sdk),
        'oscairnClap': c['OSCAIRN_CLAP_COMMIT'],
    }
    layouts = pack_layouts(dist)
    if layouts:
        manifest['layouts'] = layouts
    if c.get('INIT_FILE'):
        init_path = os.path.join(dist, c['INIT_FILE'])
        if not os.path.isfile(init_path):
            sys.exit(f"manifest.py: {init_path} missing; run tools/release/init_library.py first")
        manifest['dependencies'] = {'packages': [{'id': c['INIT_LIBRARY_ID'], 'version': version}]}
        manifest['init'] = {
            'library': {
                'file': c['INIT_FILE'],
                'sha256': sha256(init_path),
                'size': os.path.getsize(init_path),
                'license': c['INIT_LICENSE'],
            },
            'sound': c['INIT_SOUND'],
        }

    with open(out, 'w', encoding='utf-8') as f:
        json.dump(manifest, f, indent=2)
        f.write('\n')
    print(
        f"manifest.py: wrote {out} ({len(builds)} build(s), package {version}, "
        f"commit {revision[:12]}, built {datetime.datetime.now(datetime.timezone.utc):%Y-%m-%d})"
    )


if __name__ == '__main__':
    main()
