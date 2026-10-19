"""Verify the committed ABI indices against Valve's fixed SDK header."""
import hashlib
import json
from pathlib import Path
import re
import urllib.request

here = Path(__file__).resolve().parent
root = here.parents[1]
spec = json.loads((here / "openvr-abi.json").read_text(encoding="utf-8"))
cached = root / ".deps/openvr-probe/openvr_capi.h"
data = cached.read_bytes() if cached.exists() else urllib.request.urlopen(
    f"https://raw.githubusercontent.com/ValveSoftware/openvr/{spec['revision']}/headers/openvr_capi.h", timeout=30).read()
assert hashlib.sha256(data).hexdigest() == spec["header_sha256"], "SDK header hash mismatch"
text = data.decode("utf-8")
def functions(name):
    body = re.search(r"struct VR_" + name + r"_FnTable\s*\{(.*?)\n\};", text, re.S).group(1)
    return re.findall(r"OPENVR_FNTABLE_CALLTYPE \*(\w+)\)", body)
for interface, indices in (("IVROverlay", spec["fn_table"]), ("IVRSystem", spec["system_fn_table"])):
    names = functions(interface)
    for name, index in indices.items():
        assert names[index] == name, (interface, name, index, names[index])
    print(f"{interface}: {len(names)} entries, {len(indices)} used indices verified")
assert f'"{spec["interface"]}"' in text
assert f'"{spec["system_interface"]}"' in text
print("Pinned OpenVR header SHA-256 and interface versions verified.")
