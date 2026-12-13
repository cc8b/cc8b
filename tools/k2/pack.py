"""Turn a linked cc8b bank-zero image into a bare-metal K2 PGZ."""
import argparse
import json
from pathlib import Path


def segment(address, data=b""):
    return address.to_bytes(3, "little") + len(data).to_bytes(3, "little") + data


def pack(binary, function):
    layout = json.loads(binary.with_suffix(".json").read_text())
    cpu = layout["target"]
    if cpu not in ("nmos6502", "w65c816"):
        raise ValueError(f"unsupported K2 processor {cpu}")
    symbol = layout["exports"].get(function)
    if not symbol or any(k.startswith(function + "__arg") for k in symbol):
        raise ValueError("choose an exported entry point taking no arguments")

    code = binary.read_bytes()
    initializer = binary.with_name(layout["ram_initializer"]).read_bytes()
    start = layout["rom_origin"]
    ram = layout["ram_origin"]
    entry = symbol["entry"]
    if (len(code) != layout["rom_bytes"]
            or len(initializer) != layout["initialized_ram_bytes"]
            or not 0x200 <= ram <= ram + len(initializer) <= ram + layout["ram_bytes"] <= start
            or not start <= entry < start + layout["code_bytes"] <= start + len(code)):
        raise ValueError("cc8b image and layout disagree")

    # The cold loader supplies zeroed RAM and reset registers. Keep I/O
    # visible at $c000. Run the exported function once, stop if it returns.
    boot = start + len(code)
    setup = b"\x18\xfb" if cpu == "w65c816" else b""  # CLC, XCE
    stub = setup + b"\x20" + entry.to_bytes(2, "little") + b"\xdb"  # JSR, STP
    if boot + len(stub) > 0xc000:
        raise ValueError("image would overlap the K2 MMU I/O window")
    image = b"Z"
    if initializer:
        image += segment(ram, initializer)
    image += segment(start, code + stub) + segment(boot)
    output = binary.with_suffix(".pgz")
    if output == binary:
        raise ValueError("expected a cc8b .bin file")
    output.write_bytes(image)
    print(f"{output.name} has {len(code)} payload bytes with {cpu} entry ${entry:04x}", flush=True)
    return output


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path, help="cc8b --link .bin with .json and .data.bin alongside")
    parser.add_argument("--entry", default="main", help="exported C routine to call once")
    args = parser.parse_args()
    try:
        pack(args.binary, args.entry)
    except (OSError, KeyError, TypeError, ValueError, OverflowError) as error:
        parser.error(str(error))
