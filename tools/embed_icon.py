# -*- coding: utf-8 -*-
"""Embeds the application icon into a PE executable.

The GNU toolchain used for this project has no resource compiler (no
`windres` / `rc.exe`), so the `.rsrc` section is appended directly: the icon
group is written as a standard Win32 resource directory (RT_ICON +
RT_GROUP_ICON, language en-US) and the PE headers are patched to point at it.

Usage:  python tools/embed_icon.py <exe> <app.ico> [<out.exe>]
"""
import struct
import sys


def align(v, a):
    return (v + a - 1) // a * a


def read_ico(path):
    d = open(path, "rb").read()
    _, kind, count = struct.unpack_from("<HHH", d, 0)
    if kind != 1:
        raise SystemExit("not an icon file: %s" % path)
    entries = []
    for i in range(count):
        w, h, cc, rsv, planes, bpp, size, off = struct.unpack_from("<BBBBHHII", d, 6 + i * 16)
        entries.append((w, h, cc, rsv, planes, bpp, d[off:off + size]))
    return entries


def build_rsrc(entries, rsrc_va, name_id=101, lang=0x0409):
    resources = []
    for i, (_, _, _, _, _, _, data) in enumerate(entries):
        resources.append((3, i + 1, lang, data))  # RT_ICON
    group = struct.pack("<HHH", 0, 1, len(entries))
    for i, (w, h, cc, rsv, planes, bpp, data) in enumerate(entries):
        group += struct.pack("<BBBBHHIH", w, h, cc, rsv, planes, bpp, len(data), i + 1)
    resources.append((14, name_id, lang, group))  # RT_GROUP_ICON

    types = {}
    for t, name, lg, data in resources:
        types.setdefault(t, {}).setdefault(name, []).append((lg, data))

    def dir_size(n):
        return 16 + 8 * n

    offset = 0

    def alloc(size):
        nonlocal offset
        o = offset
        offset += size
        return o

    root = alloc(dir_size(len(types)))
    type_dir = {t: alloc(dir_size(len(names))) for t, names in types.items()}
    name_dir = {}
    for t, names in types.items():
        for name, langs in names.items():
            name_dir[(t, name)] = alloc(dir_size(len(langs)))
    data_entry = {(t, n, l): alloc(16) for t, n, l, _ in resources}
    blob = {}
    for t, n, l, data in resources:
        blob[(t, n, l)] = alloc(len(data))
        offset = align(offset, 4)
    total = offset

    out = bytearray(total)

    def write_dir(off, ids, targets, is_dir):
        struct.pack_into("<IIHHHH", out, off, 0, 0, 0, 0, 0, len(ids))
        for i, (ident, target) in enumerate(zip(ids, targets)):
            struct.pack_into(
                "<II",
                out,
                off + 16 + i * 8,
                ident,
                (target | 0x80000000) if is_dir else target,
            )

    type_ids = sorted(types)
    write_dir(root, type_ids, [type_dir[t] for t in type_ids], True)
    for t in type_ids:
        names = sorted(types[t])
        write_dir(type_dir[t], names, [name_dir[(t, n)] for n in names], True)
        for n in names:
            langs = sorted(lg for lg, _ in types[t][n])
            # The name directory's entries are the languages; each points
            # directly at its IMAGE_RESOURCE_DATA_ENTRY (no extra level).
            write_dir(
                name_dir[(t, n)],
                langs,
                [data_entry[(t, n, lg)] for lg in langs],
                False,
            )
            for lg in langs:
                data = next(d for l, d in types[t][n] if l == lg)
                struct.pack_into(
                    "<IIII",
                    out,
                    data_entry[(t, n, lg)],
                    rsrc_va + blob[(t, n, lg)],
                    len(data),
                    0,
                    0,
                )
                out[blob[(t, n, lg)]:blob[(t, n, lg)] + len(data)] = data
    return bytes(out)


def embed(exe_path, ico_path, out_path):
    pe = bytearray(open(exe_path, "rb").read())
    e_lfanew = struct.unpack_from("<I", pe, 0x3C)[0]
    if pe[e_lfanew:e_lfanew + 4] != b"PE\0\0":
        raise SystemExit("not a PE file")
    nsec = struct.unpack_from("<H", pe, e_lfanew + 6)[0]
    opt_size = struct.unpack_from("<H", pe, e_lfanew + 20)[0]
    opt = e_lfanew + 24
    magic = struct.unpack_from("<H", pe, opt)[0]
    is64 = magic == 0x20B
    file_align = struct.unpack_from("<I", pe, opt + 36)[0]
    sect_align = struct.unpack_from("<I", pe, opt + 32)[0]
    dd = opt + (112 if is64 else 96)
    rsrc_rva, rsrc_size = struct.unpack_from("<II", pe, dd + 2 * 8)
    if rsrc_rva != 0:
        raise SystemExit("executable already has a resource directory")

    sec_table = opt + opt_size
    last = None
    for i in range(nsec):
        base = sec_table + i * 40
        name, vsize, vaddr, rsize, rptr = struct.unpack_from("<8sIIII", pe, base)
        last = (name, vsize, vaddr, rsize, rptr)
    # space check: the new section header must fit before the first raw section
    # `.bss` and friends carry no raw data (pointer 0): ignore them
    first_raw = min(
        ptr
        for ptr in (
            struct.unpack_from("<I", pe, sec_table + i * 40 + 20)[0] for i in range(nsec)
        )
        if ptr > 0
    )
    new_hdr = sec_table + nsec * 40
    if new_hdr + 40 > first_raw:
        # The linker packed the headers tightly: grow the header area by
        # inserting padding in front of the first section and shifting every
        # raw pointer (the layout the loader expects stays intact).
        pad = align(new_hdr + 40 - first_raw, file_align)
        pe[first_raw:first_raw] = b"\0" * pad
        for i in range(nsec):
            base = sec_table + i * 40
            ptr = struct.unpack_from("<I", pe, base + 20)[0]
            if ptr > 0:
                struct.pack_into("<I", pe, base + 20, ptr + pad)
        size_of_headers = struct.unpack_from("<I", pe, opt + 60)[0]
        struct.pack_into("<I", pe, opt + 60, size_of_headers + pad)
        first_raw += pad

    rsrc_va = align(last[2] + max(last[1], last[3]), sect_align)
    data = build_rsrc(read_ico(ico_path), rsrc_va)
    raw_size = align(len(data), file_align)
    raw_ptr = align(len(pe), file_align)
    pe += b"\0" * (raw_ptr - len(pe))
    pe += data + b"\0" * (raw_size - len(data))

    hdr = bytearray(40)
    hdr[0:8] = b".rsrc\0\0\0"
    struct.pack_into("<IIII", hdr, 8, len(data), rsrc_va, raw_size, raw_ptr)
    struct.pack_into("<HH", hdr, 24, 0, 0)  # PointerToRelocations / PointerToLinenumbers
    struct.pack_into("<I", hdr, 36, 0x40000040)  # initialized data, read, 4-byte aligned
    pe[new_hdr:new_hdr + 40] = hdr

    struct.pack_into("<H", pe, e_lfanew + 6, nsec + 1)
    size_of_image = align(rsrc_va + len(data), sect_align)
    struct.pack_into("<I", pe, opt + 56, size_of_image)
    # initialised data grows (optional header field, kept consistent)
    init_data = struct.unpack_from("<I", pe, opt + 8)[0]
    struct.pack_into("<I", pe, opt + 8, init_data + raw_size)
    struct.pack_into("<II", pe, dd + 2 * 8, rsrc_va, len(data))
    struct.pack_into("<I", pe, opt + 64, 0)  # checksum: leave to the loader

    open(out_path, "wb").write(pe)
    print("embedded %d icon images -> %s (.rsrc rva 0x%X, %d bytes)" % (
        len(read_ico(ico_path)), out_path, rsrc_va, len(data)))


if __name__ == "__main__":
    if len(sys.argv) < 3:
        raise SystemExit(__doc__)
    exe, ico = sys.argv[1], sys.argv[2]
    out = sys.argv[3] if len(sys.argv) > 3 else exe
    embed(exe, ico, out)
