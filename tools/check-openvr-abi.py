#!/usr/bin/env python3
"""Verify the product's pinned Valve function tables; no VR runtime is loaded."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import urllib.request

ROOT = Path(__file__).resolve().parents[1]
CRATE = ROOT / 'crates/vsm-vr'

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--header', type=Path)
    args = parser.parse_args()
    spec = json.loads((CRATE / 'openvr-abi.json').read_text(encoding='utf-8'))
    if args.header:
        data = args.header.read_bytes()
    else:
        url = f"https://raw.githubusercontent.com/ValveSoftware/openvr/{spec['revision']}/headers/openvr_capi.h"
        data = urllib.request.urlopen(url, timeout=30).read()
    assert hashlib.sha256(data).hexdigest() == spec['header_sha256'], 'Pinned header hash mismatch'
    header = data.decode()
    source = (CRATE / 'src/steamvr.rs').read_text(encoding='utf-8')
    constants = (CRATE / 'src/openvr_abi.rs').read_text(encoding='utf-8')
    for table, contract in spec['tables'].items():
        body = re.search(r'struct VR_' + table + r'_FnTable\s*\{(.*?)\n\};', header, re.S).group(1)
        functions = re.findall(r'OPENVR_FNTABLE_CALLTYPE \*(\w+)\)', body)
        assert len(functions) == contract['count'], table
        assert contract['version'] in header and contract['version'] in source
        for name, (constant, index) in contract['functions'].items():
            assert functions[index] == name, (table, name, index)
            assert re.search(r'pub const ' + constant + r': usize = ' + str(index) + r';', constants), constant
            assert 'abi::' + constant in source, constant
        print(f"{contract['version']}: {len(contract['functions'])} function indices verified")
    assert not re.search(r'function\([^,]+, \d+\)', source), 'Unverified literal function-table index'
    print('Pinned OpenVR header SHA-256 and product ABI verified')

if __name__ == '__main__':
    main()
