#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The plugin's own version, id and name, read from its source (no duplicated constant).

Reads [workspace.package] version from PLUGIN_VERSION_FILE (Cargo.toml) and the Descriptor's
id and name from PLUGIN_SOURCE_FILE (crates/piano-clap/src/plugin.rs). Used by manifest.py
(to cross-check the tag) and by the release workflow (a dry run has no tag, so it derives one).
"""
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from release_conf import REPO, conf


def descriptor():
    c = conf()
    toml = open(os.path.join(REPO, c['PLUGIN_VERSION_FILE']), encoding='utf-8').read()
    source = open(os.path.join(REPO, c['PLUGIN_SOURCE_FILE']), encoding='utf-8').read()
    section = re.search(r'^\[(?:workspace\.)?package\]\s*$(.*?)(?=^\[|\Z)', toml, re.M | re.S)
    ver = section and re.search(r'^version\s*=\s*"([^"]*)"', section.group(1), re.M)
    desc = re.search(
        r'Descriptor\s*\{\s*id:\s*c"([^"]+)",\s*name:\s*c"([^"]+)"',
        source,
        re.S,
    )
    if not (ver and desc):
        sys.exit(
            f"version.py: no version/id/name in {c['PLUGIN_VERSION_FILE']} and {c['PLUGIN_SOURCE_FILE']}"
        )
    return {'version': ver.group(1), 'id': desc.group(1), 'name': desc.group(2)}


if __name__ == '__main__':
    print(descriptor()['version'])
