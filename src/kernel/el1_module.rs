//! Bounded parser for fixed-address native EL1 modules.
//!
//! No relocations or dynamic linking: symbols resolve to a kernel-owned
//! executable alias, and every segment/symbol must stay inside its 2 MiB span.

use alloc::vec::Vec;

pub const EL1_MODULE_ALIAS_BASE: usize = 0x2_0000_0000;
pub const EL1_MODULE_LOAD_BYTES: usize = 2 * 1024 * 1024;
const PT_LOAD: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct El1Segment {
    pub file_offset: usize,
    pub vaddr: usize,
    pub file_size: usize,
    pub mem_size: usize,
    pub writable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct El1Metadata {
    pub init: usize,
    pub irq: Option<usize>,
    pub poll: Option<usize>,
    pub deinit: usize,
    pub segments: Vec<El1Segment>,
}

fn u16_at(bytes: &[u8], offset: usize) -> Result<u16, &'static str> {
    let raw = bytes.get(offset..offset + 2).ok_or("el1: truncated u16")?;
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn u32_at(bytes: &[u8], offset: usize) -> Result<u32, &'static str> {
    let raw = bytes.get(offset..offset + 4).ok_or("el1: truncated u32")?;
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn u64_at(bytes: &[u8], offset: usize) -> Result<u64, &'static str> {
    let raw = bytes.get(offset..offset + 8).ok_or("el1: truncated u64")?;
    Ok(u64::from_le_bytes([
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
    ]))
}

fn range(offset: usize, len: usize, total: usize) -> Result<(), &'static str> {
    let end = offset.checked_add(len).ok_or("el1: range overflow")?;
    if end > total {
        return Err("el1: range exceeds package");
    }
    Ok(())
}

fn symbol_name<'a>(strings: &'a [u8], offset: usize) -> Result<&'a str, &'static str> {
    let tail = strings
        .get(offset..)
        .ok_or("el1: symbol name outside string table")?;
    let end = tail
        .iter()
        .position(|b| *b == 0)
        .ok_or("el1: unterminated symbol")?;
    core::str::from_utf8(&tail[..end]).map_err(|_| "el1: symbol is not UTF-8")
}

fn parse_symbol<'a>(
    image: &[u8],
    symtab_offset: usize,
    index: usize,
    strings: &'a [u8],
) -> Result<(usize, &'a str), &'static str> {
    let offset = symtab_offset
        .checked_add(index.checked_mul(24).ok_or("el1: symbol overflow")?)
        .ok_or("el1: symbol overflow")?;
    range(offset, 24, image.len())?;
    let name_offset = u32_at(image, offset)? as usize;
    let value = u64_at(image, offset + 8)? as usize;
    let name = symbol_name(strings, name_offset)?;
    Ok((value, name))
}

fn find_symbol(
    image: &[u8],
    symtab_offset: usize,
    symbol_count: usize,
    strings: &[u8],
    wanted: &str,
) -> Result<Option<usize>, &'static str> {
    for index in 0..symbol_count {
        let (value, name) = parse_symbol(image, symtab_offset, index, strings)?;
        if name == wanted {
            if !(EL1_MODULE_ALIAS_BASE..EL1_MODULE_ALIAS_BASE + EL1_MODULE_LOAD_BYTES)
                .contains(&value)
            {
                return Err("el1: exported symbol is outside the load window");
            }
            return Ok(Some(value));
        }
    }
    Ok(None)
}

pub fn parse(image: &[u8], resident: bool, irq: bool) -> Result<El1Metadata, &'static str> {
    if image.len() < 64 || &image[..4] != b"\x7fELF" {
        return Err("el1: not an ELF64 image");
    }
    if image[4] != 2 || image[5] != 1 || u16_at(image, 16)? != 2 || u16_at(image, 18)? != 183 {
        return Err("el1: expected a static AArch64 executable");
    }
    let phoff = u64_at(image, 32)? as usize;
    let shoff = u64_at(image, 40)? as usize;
    let phentsize = usize::from(u16_at(image, 54)?);
    let phnum = usize::from(u16_at(image, 56)?);
    let shentsize = usize::from(u16_at(image, 58)?);
    let shnum = usize::from(u16_at(image, 60)?);
    if phentsize != 56 || shentsize != 64 || phnum == 0 || shnum == 0 {
        return Err("el1: invalid header layout");
    }
    range(
        phoff,
        phnum.checked_mul(56).ok_or("el1: phdr overflow")?,
        image.len(),
    )?;
    range(
        shoff,
        shnum.checked_mul(64).ok_or("el1: shdr overflow")?,
        image.len(),
    )?;

    let mut segments = Vec::new();
    for index in 0..phnum {
        let offset = phoff + index * 56;
        if u32_at(image, offset)? != PT_LOAD {
            continue;
        }
        let file_offset = u64_at(image, offset + 8)? as usize;
        let vaddr = u64_at(image, offset + 16)? as usize;
        let file_size = u64_at(image, offset + 32)? as usize;
        let mem_size = u64_at(image, offset + 40)? as usize;
        if mem_size == 0 {
            continue;
        }
        if vaddr < EL1_MODULE_ALIAS_BASE
            || vaddr.checked_add(mem_size).ok_or("el1: segment overflow")?
                > EL1_MODULE_ALIAS_BASE + EL1_MODULE_LOAD_BYTES
        {
            return Err("el1: segment is outside the load window");
        }
        if file_size > mem_size {
            return Err("el1: segment file size exceeds memory size");
        }
        range(file_offset, file_size, image.len())?;
        segments.push(El1Segment {
            file_offset,
            vaddr,
            file_size,
            mem_size,
            writable: u32_at(image, offset + 4)? & 2 != 0,
        });
    }
    if segments.is_empty() {
        return Err("el1: no loadable segments");
    }

    let mut symtab = None;
    for index in 0..shnum {
        let offset = shoff + index * 64;
        if u32_at(image, offset + 4)? != SHT_SYMTAB {
            continue;
        }
        let section_offset = u64_at(image, offset + 24)? as usize;
        let section_size = u64_at(image, offset + 32)? as usize;
        let entsize = u64_at(image, offset + 56)? as usize;
        let strings_index = u32_at(image, offset + 40)? as usize;
        if entsize != 24 || !section_size.is_multiple_of(24) || strings_index >= shnum {
            return Err("el1: invalid symbol table");
        }
        range(section_offset, section_size, image.len())?;
        let strings_header = shoff + strings_index * 64;
        if u32_at(image, strings_header + 4)? != SHT_STRTAB {
            return Err("el1: symbol strings are not a string table");
        }
        let strings_offset = u64_at(image, strings_header + 24)? as usize;
        let strings_size = u64_at(image, strings_header + 32)? as usize;
        range(strings_offset, strings_size, image.len())?;
        symtab = Some((
            section_offset,
            section_size / 24,
            &image[strings_offset..strings_offset + strings_size],
        ));
        break;
    }
    let (symtab_offset, symbol_count, strings) = symtab.ok_or("el1: missing symbol table")?;
    let init = find_symbol(
        image,
        symtab_offset,
        symbol_count,
        strings,
        "nx_module_init",
    )?
    .ok_or("el1: missing nx_module_init")?;
    let deinit = find_symbol(
        image,
        symtab_offset,
        symbol_count,
        strings,
        "nx_module_deinit",
    )?
    .ok_or("el1: missing nx_module_deinit")?;
    let irq_entry = if irq {
        Some(
            find_symbol(image, symtab_offset, symbol_count, strings, "nx_module_irq")?
                .ok_or("el1: missing nx_module_irq")?,
        )
    } else {
        None
    };
    let poll = if resident {
        Some(
            find_symbol(
                image,
                symtab_offset,
                symbol_count,
                strings,
                "nx_module_poll",
            )?
            .ok_or("el1: missing nx_module_poll")?,
        )
    } else {
        None
    };
    Ok(El1Metadata {
        init,
        irq: irq_entry,
        poll,
        deinit,
        segments,
    })
}
