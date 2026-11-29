import importlib.util
import json
import subprocess
from collections import Counter
from pathlib import Path

root = Path(__file__).resolve().parents[2]
metadata = json.loads(subprocess.check_output([
    "cargo", "+1.98.1", "metadata", "--locked", "--format-version", "1",
    "--filter-platform", "x86_64-pc-windows-msvc", "--manifest-path",
    str(root / "experiments/steamvr-gpui/Cargo.toml")], cwd=root))
(root / "out/steamvr-gpui/metadata.json").write_text(json.dumps(metadata), encoding="utf-8")
spec = importlib.util.spec_from_file_location('notices', root / 'tools/rust_notices.py')
notices = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notices)
packages = {p['id']: p for p in metadata['packages']}
nodes = {n['id']: n for n in metadata['resolve']['nodes']}
pending, seen, bad, rows = [metadata['resolve']['root']], set(), [], []
while pending:
    key = pending.pop()
    if key in seen:
        continue
    seen.add(key)
    package = packages[key]
    try:
        notices.check(package)
    except ValueError as error:
        bad.append(str(error))
    rows.append({k: package[k] for k in ['name', 'version', 'license']})
    pending.extend(dep['pkg'] for dep in nodes[key]['deps']
                   if any(kind['kind'] != 'dev' for kind in dep['dep_kinds']))
rows.sort(key=lambda row: (row['name'], row['version']))
result = {'scope': 'Windows normal and build dependencies, including local upstream crates',
          'packages': len(rows), 'review_required': bad,
          'licenses': dict(Counter(row['license'] for row in rows)), 'inventory': rows}
(root / 'out/steamvr-gpui/licenses.json').write_text(json.dumps(result, indent=2) + '\n', encoding='utf-8')
print(json.dumps({k: v for k, v in result.items() if k != 'inventory'}, indent=2))
raise SystemExit(bool(bad))
