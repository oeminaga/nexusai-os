//! Minimal ELF64 (little-endian, AArch64) PT_LOAD parser. PURE: no `crate::` refs.
//! Used by the skeleton to load BL31 segments. Spec: ELF64 / SysV ABI.

pub const PT_LOAD: u32 = 1;

#[derive(Debug, PartialEq, Eq)]
pub enum ElfErr {
    BadMagic,
    NotElf64Le,
    Truncated,
}

#[derive(Copy, Clone, Debug)]
pub struct Segment {
    pub file_off: usize,
    pub paddr: u64,
    pub filesz: usize,
    pub memsz: usize,
}

#[derive(Copy, Clone, Debug)]
pub struct Elf64Load {
    pub entry: u64,
    phoff: usize,
    phentsize: usize,
    phnum: usize,
}

fn rd_u16(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(o)?, *b.get(o + 1)?]))
}
fn rd_u32(b: &[u8], o: usize) -> Option<u32> {
    let s = b.get(o..o + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn rd_u64(b: &[u8], o: usize) -> Option<u64> {
    let s = b.get(o..o + 8)?;
    Some(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

pub fn parse(image: &[u8]) -> Result<Elf64Load, ElfErr> {
    if image.get(0..4) != Some(&[0x7f, b'E', b'L', b'F']) {
        return Err(ElfErr::BadMagic);
    }
    if image.get(4) != Some(&2) || image.get(5) != Some(&1) {
        return Err(ElfErr::NotElf64Le); // class64 + LSB
    }
    let entry = rd_u64(image, 24).ok_or(ElfErr::Truncated)?;
    let phoff = rd_u64(image, 32).ok_or(ElfErr::Truncated)? as usize;
    let phentsize = rd_u16(image, 54).ok_or(ElfErr::Truncated)? as usize;
    let phnum = rd_u16(image, 56).ok_or(ElfErr::Truncated)? as usize;
    Ok(Elf64Load {
        entry,
        phoff,
        phentsize,
        phnum,
    })
}

impl Elf64Load {
    pub fn segments<'a>(&self, image: &'a [u8]) -> SegIter<'a> {
        SegIter {
            image,
            base: self.phoff,
            ent: self.phentsize,
            left: self.phnum,
        }
    }
}

pub struct SegIter<'a> {
    image: &'a [u8],
    base: usize,
    ent: usize,
    left: usize,
}

impl<'a> Iterator for SegIter<'a> {
    type Item = Segment;
    fn next(&mut self) -> Option<Segment> {
        while self.left > 0 {
            let ph = self.base;
            self.base += self.ent;
            self.left -= 1;
            // program header: p_type(0) p_flags(4) p_offset(8) p_vaddr(16)
            //                 p_paddr(24) p_filesz(32) p_memsz(40) p_align(48)
            let ptype = rd_u32(self.image, ph)?;
            if ptype != PT_LOAD {
                continue;
            }
            return Some(Segment {
                file_off: rd_u64(self.image, ph + 8)? as usize,
                paddr: rd_u64(self.image, ph + 24)?,
                filesz: rd_u64(self.image, ph + 32)? as usize,
                memsz: rd_u64(self.image, ph + 40)? as usize,
            });
        }
        None
    }
}
