"""Optional Windows PDH GPU-engine sampling, limited to the named probe PID."""
import ctypes as c
from ctypes import wintypes as w
import json
from pathlib import Path
import sys
import time

class ValueUnion(c.Union):
    _fields_ = [("doubleValue", c.c_double), ("largeValue", c.c_longlong)]
class Value(c.Structure):
    _fields_ = [("status", w.DWORD), ("value", ValueUnion)]
class Item(c.Structure):
    _fields_ = [("name", w.LPWSTR), ("value", Value)]

def sample(pid, seconds=60):
    pdh = c.WinDLL("pdh")
    pdh.PdhOpenQueryW.argtypes = [w.LPCWSTR, c.c_size_t, c.POINTER(w.HANDLE)]
    pdh.PdhAddEnglishCounterW.argtypes = [w.HANDLE, w.LPCWSTR, c.c_size_t, c.POINTER(w.HANDLE)]
    pdh.PdhCollectQueryData.argtypes = [w.HANDLE]
    pdh.PdhGetFormattedCounterArrayW.argtypes = [w.HANDLE, w.DWORD, c.POINTER(w.DWORD), c.POINTER(w.DWORD), c.c_void_p]
    pdh.PdhCloseQuery.argtypes = [w.HANDLE]
    def check(status):
        if status:
            raise RuntimeError(f"PDH status 0x{status & 0xffffffff:08x}")
    query, counter = w.HANDLE(), w.HANDLE()
    check(pdh.PdhOpenQueryW(None, 0, c.byref(query)))
    rows = []
    try:
        check(pdh.PdhAddEnglishCounterW(query, r"\GPU Engine(*)\Utilization Percentage", 0, c.byref(counter)))
        check(pdh.PdhCollectQueryData(query))
        for _ in range(max(1, seconds // 5)):
            time.sleep(5)
            check(pdh.PdhCollectQueryData(query))
            size, count = w.DWORD(), w.DWORD()
            status = pdh.PdhGetFormattedCounterArrayW(counter, 0x200, c.byref(size), c.byref(count), None)
            if status & 0xffffffff != 0x800007d2:
                check(status)
            buffer = c.create_string_buffer(size.value)
            check(pdh.PdhGetFormattedCounterArrayW(counter, 0x200, c.byref(size), c.byref(count), buffer))
            items = c.cast(buffer, c.POINTER(Item))
            engines = {}
            for index in range(count.value):
                item = items[index]
                if item.name.startswith(f"pid_{pid}_") and item.value.status in (0, 1):
                    engines[item.name] = item.value.value.doubleValue
            rows.append({"elapsed": len(rows) * 5 + 5, "engines": engines})
    finally:
        pdh.PdhCloseQuery(query)
    return {"pid": pid, "scope": "Probe PID GPU engines only; compositor and WebView2 children excluded",
            "samples": rows, "available": any(row["engines"] for row in rows)}

if __name__ == "__main__":
    try:
        result = sample(int(sys.argv[1]), int(sys.argv[2]) if len(sys.argv) > 2 else 60)
    except Exception as error:
        result = {"available": False, "error": str(error)}
    target = Path(sys.argv[3])
    target.write_text(json.dumps(result, indent=2), encoding="utf-8")
    print(json.dumps({"available": result["available"], "file": str(target), "error": result.get("error")}))
