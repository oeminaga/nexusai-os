#!/usr/bin/env python3
"""Generate Rust descriptor packers from Mesa panfrost genxml (v10.xml).

The Mali "v10" (Valhall CSF) descriptor layouts are defined authoritatively in
Mesa's `src/panfrost/lib/genxml/v10.xml`. Hand-transcribing field offsets into
Rust has repeatedly introduced bugs (pack_shader_env offset, DRAW_DESC_SIZE,
the bit2=tiler mislabel). This generator makes the XML the single source of
truth: it emits one `#[derive(Clone, Copy)] struct` + `pack(&self, out)` per
selected genxml `<struct>`, with field offsets, sizes, modifiers, enum values,
and byte sizes all taken directly from the XML.

Semantics match Mesa's gen_pack.py:
  * `start="word:bit"` -> absolute bit position = word*32 + bit
  * modifiers: minus(N) -> v-N, shr(N) -> v>>N, align(N) -> ALIGN_POT(v,N),
    log2 -> log2(v)
  * struct `size` attribute is in DWORDS (32-bit words); byte size = size*4,
    else computed from the max field extent rounded up to `align` bytes.
  * little-endian bit packing.

Union/overlay handling: genxml lets several fields share the same bits (e.g.
Tiler Context Weights@8 overlaps Scratch@8; Render Target YUV/AFBC overlays@0).
We emit fields in document order and SKIP any field whose bit range overlaps an
already-emitted field — i.e. the first (scalar) member of a union wins and the
later sub-struct overlay is dropped. This is exactly what a fresh-descriptor
packer needs; overlay variants are not used by the clear/fragment path.

Usage:
  python3 tools/mali_genxml_to_rust.py \
      .state/mesa/src/panfrost/lib/genxml/v10.xml \
      src/drivers/mali/genxml_v10.rs
"""

import sys
import re
import xml.etree.ElementTree as ET  # nosemgrep: python.lang.security.use-defused-xml.use-defused-xml -- host developer tool parsing local, trusted files

# Structs to generate, in dependency order (nested sub-structs first).
TARGET_STRUCTS = [
    "RT Buffer",
    "RT Clear",
    "Framebuffer Parameters",
    "Render Target",
    "Tiler Heap",
    "Tiler Context",
    # DCD chain for RUN_FULLSCREEN fragment draws.
    # "Scissor" has layout="cs" (CS-register offsets, not a flat memory struct);
    # word addresses 0x2a/0x2b map to byte 168/172, so the generated struct is
    # ~176 bytes — not a compact hardware-memory packer, but the generator emits
    # it correctly for completeness.
    "Scissor",
    # "Shader Program" size="8" dwords (32 bytes); its "Preload" sub-struct at
    # word 1 is not a target so it is skipped, leaving scalar word-0 fields +
    # Binary address at word 2.
    "Shader Program",
    # "Blend" size="4" dwords (16 bytes); Blend Equation and Internal Blend
    # sub-structs at words 1/2 are not targets and are skipped, leaving the
    # scalar word-0 fields (Load Destination, Alpha To One, Enable, sRGB,
    # Round to FB precision, Constant).
    "Blend",
    # "Shader Environment" size="16" dwords (64 bytes); standalone memory struct.
    "Shader Environment",
    # "Draw No CS" is the 128-byte Draw Call Descriptor (DCD) consumed by
    # RUN_FULLSCREEN. It embeds Shader Environment as a sub-struct at word 16
    # (byte 64), which is why Shader Environment must precede it in this list.
    "Draw No CS",
]


# Rust keywords that are valid as raw identifiers (r#kw). crate/self/super/Self
# cannot be raw, but no genxml field name hits those.
_RUST_KEYWORDS = {
    "as", "break", "const", "continue", "dyn", "else", "enum", "extern", "false",
    "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "static", "struct", "trait", "true", "type", "unsafe",
    "use", "where", "while", "async", "await",
}


def snake(name):
    s = re.sub(r"[^0-9a-zA-Z]+", "_", name.strip())
    s = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", s)
    s = s.strip("_").lower()
    if s in _RUST_KEYWORDS:
        s = "r#" + s
    return s


def camel(name):
    return "".join(p.capitalize() for p in re.split(r"[^0-9a-zA-Z]+", name.strip()) if p)


def rust_uint_ty(bits):
    if bits <= 8:
        return "u8"
    if bits <= 16:
        return "u16"
    if bits <= 32:
        return "u32"
    return "u64"


class Field:
    def __init__(self, el, enums, structs):
        self.name = el.attrib["name"]
        self.ident = snake(self.name)
        word, bit = el.attrib["start"].split(":")
        self.start = int(word, 0) * 32 + int(bit)
        self.size = int(el.attrib["size"])
        self.type = el.attrib.get("type", "uint")
        self.modifier = el.attrib.get("modifier")
        self.default = el.attrib.get("default")
        self.is_struct = self.type in structs
        self.is_enum = self.type in enums
        # The Rust field holds the PRE-modifier (input) value. A shr(N) modifier
        # widens the input range by N bits beyond the on-wire `size`, so the Rust
        # type must be sized from size+N, not size. (minus/align/log2 don't widen
        # the input range.)
        self.input_bits = self.size
        if self.modifier and self.modifier.startswith("shr("):
            self.input_bits += int(self.modifier[4:-1])
        # Resolve default to a numeric value where possible (enum name or int).
        self.default_val = 0
        if self.default is not None:
            if self.is_enum and self.default in enums[self.type]:
                self.default_val = enums[self.type][self.default]
            else:
                try:
                    self.default_val = int(self.default, 0)
                except ValueError:
                    self.default_val = 0

    @property
    def end(self):
        return self.start + self.size  # exclusive


def parse_enums(root):
    enums = {}
    for e in root.findall("enum"):
        vals = {}
        for v in e.findall("value"):
            vals[v.attrib["name"]] = int(v.attrib["value"], 0)
        enums[e.attrib["name"]] = vals
    return enums


def struct_byte_size(el, fields):
    if "size" in el.attrib:
        return int(el.attrib["size"]) * 4  # dwords -> bytes
    max_bit = max((f.end for f in fields), default=0)
    nbytes = (max_bit + 7) // 8
    align = int(el.attrib.get("align", "1"))
    return (nbytes + align - 1) // align * align


def select_fields(el, enums, structs):
    """Return the fields to pack, resolving genxml unions/overlays.

    Rule: a sub-struct field is included only if its type is itself a generated
    target struct (so overlay variants like YUV/AFBC and HW-filled sub-structs
    like Tiler Weights/State are dropped). Any field overlapping an
    already-included field is skipped. This yields the plain-scalar
    interpretation of a union (e.g. linear RGB render target), which is what the
    clear/fragment path needs.
    """
    occupied = []  # list of (start, end) of included fields
    out = []
    for fe in el.findall("field"):
        f = Field(fe, enums, structs)
        if f.is_struct and f.type not in TARGET_STRUCTS:
            continue
        overlaps = any(f.start < e and s < f.end for (s, e) in occupied)
        if overlaps:
            continue
        occupied.append((f.start, f.end))
        out.append(f)
    return out


def modifier_expr(field, val_expr):
    m = field.modifier
    if not m:
        return val_expr
    if m == "log2":
        return f"ilog2({val_expr})"
    mm = re.match(r"(shr|minus|align)\((\d+)\)", m)
    if not mm:
        return val_expr
    kind, n = mm.group(1), int(mm.group(2))
    if kind == "shr":
        return f"({val_expr}) >> {n}"
    if kind == "minus":
        return f"({val_expr}).wrapping_sub({n})"
    if kind == "align":
        return f"align_pot({val_expr}, {n})"
    return val_expr


def gen_struct(el, enums, structs):
    name = el.attrib["name"]
    cname = camel(name)
    fields = select_fields(el, enums, structs)
    byte_size = struct_byte_size(el, fields)

    lines = []
    lines.append(f"/// v10 genxml `{name}` ({byte_size} bytes). Generated from v10.xml.")
    lines.append("#[derive(Clone, Copy)]")
    lines.append(f"pub struct {cname} {{")
    for f in fields:
        if f.is_struct:
            lines.append(f"    pub {f.ident}: {camel(f.type)},")
        elif f.size == 1 and f.type == "bool":
            lines.append(f"    pub {f.ident}: bool,")
        elif f.type == "address" or f.input_bits > 32:
            lines.append(f"    pub {f.ident}: u64,")
        else:
            lines.append(f"    pub {f.ident}: {rust_uint_ty(f.input_bits)},")
    lines.append("}")
    lines.append("")
    # Default impl carries genxml defaults.
    lines.append(f"impl Default for {cname} {{")
    lines.append("    fn default() -> Self {")
    lines.append("        Self {")
    for f in fields:
        if f.is_struct:
            lines.append(f"            {f.ident}: {camel(f.type)}::default(),")
        elif f.size == 1 and f.type == "bool":
            lines.append(f"            {f.ident}: {'true' if f.default_val else 'false'},")
        elif f.type == "address" or f.input_bits > 32:
            lines.append(f"            {f.ident}: {f.default_val},")
        else:
            suffix = rust_uint_ty(f.input_bits)
            lines.append(f"            {f.ident}: {f.default_val}{suffix},")
    lines.append("        }")
    lines.append("    }")
    lines.append("}")
    lines.append("")
    lines.append(f"impl {cname} {{")
    lines.append(f"    pub const SIZE: usize = {byte_size};")
    lines.append("    /// Pack into `out` (must be >= SIZE bytes). Zeroes SIZE bytes first.")
    lines.append("    pub fn pack(&self, out: &mut [u8]) {")
    lines.append("        for b in out[..Self::SIZE].iter_mut() { *b = 0; }")
    for f in fields:
        if f.is_struct:
            byte_off = f.start // 8
            lines.append(
                f"        self.{f.ident}.pack(&mut out[{byte_off}..{byte_off} + {camel(f.type)}::SIZE]);"
            )
            continue
        val = f"self.{f.ident} as u64"
        val = modifier_expr(f, val)
        lines.append(f"        wr_bits(out, {f.start}, {f.size}, {val});")
    lines.append("    }")
    lines.append("}")
    lines.append("")
    return "\n".join(lines)


HEADER = """// @generated by tools/mali_genxml_to_rust.py from
// .state/mesa/src/panfrost/lib/genxml/v10.xml — DO NOT EDIT BY HAND.
// Regenerate with: make mali-genxml
//
// Authoritative Mali "v10" (Valhall CSF) descriptor packers. Field offsets,
// sizes, modifiers, and byte sizes come straight from the Mesa genxml so they
// cannot drift from the reference. See tools/mali_genxml_to_rust.py.
#![allow(dead_code)]

/// OR `value`'s low `num_bits` bits into `buf` starting at absolute bit
/// `start_bit`, little-endian. Matches Mesa genxml bit packing.
fn wr_bits(buf: &mut [u8], start_bit: usize, num_bits: usize, value: u64) {
    let mask = if num_bits >= 64 { u64::MAX } else { (1u64 << num_bits) - 1 };
    let mut v = value & mask;
    let mut bit = start_bit;
    let mut remaining = num_bits;
    while remaining > 0 {
        let byte = bit / 8;
        let off = bit % 8;
        let take = core::cmp::min(8 - off, remaining);
        let chunk = (v & ((1u64 << take) - 1)) as u8;
        buf[byte] |= chunk << off;
        v >>= take;
        bit += take;
        remaining -= take;
    }
}

#[inline]
fn align_pot(v: u64, a: u64) -> u64 {
    (v + a - 1) & !(a - 1)
}

#[inline]
fn ilog2(v: u64) -> u64 {
    63 - (v | 1).leading_zeros() as u64
}
"""


def main():
    if len(sys.argv) != 3:
        print("usage: mali_genxml_to_rust.py <v10.xml> <out.rs>", file=sys.stderr)
        return 1
    root = ET.parse(sys.argv[1]).getroot()  # nosemgrep: python.lang.security.use-defused-xml-parse.use-defused-xml-parse -- host developer tool parsing a local, trusted file
    enums = parse_enums(root)
    structs = {s.attrib["name"]: s for s in root.findall("struct")}

    parts = [HEADER]
    for name in TARGET_STRUCTS:
        if name not in structs:
            print(f"warning: struct {name!r} not in xml", file=sys.stderr)
            continue
        parts.append(gen_struct(structs[name], enums, structs))

    with open(sys.argv[2], "w") as f:
        f.write("\n".join(parts))
    print(f"wrote {sys.argv[2]} ({len(TARGET_STRUCTS)} structs)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
