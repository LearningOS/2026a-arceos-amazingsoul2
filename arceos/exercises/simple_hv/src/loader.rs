use crate::VM_ENTRY;
use axhal::mem::PAGE_SIZE_4K;
use axhal::paging::MappingFlags;
use axmm::AddrSpace;
use std::fs::File;
use std::io::{self, Read};

pub fn load_vm_image(fname: &str, uspace: &mut AddrSpace) -> io::Result<()> {
    let mut image = [0; PAGE_SIZE_4K];
    let mut file = File::open(fname)?;
    let mut length = 0;
    while length < image.len() {
        let count = file.read(&mut image[length..])?;
        if count == 0 {
            break;
        }
        length += count;
    }
    if length == 0 || file.read(&mut [0_u8])? != 0 {
        return Err(io::Error::InvalidInput);
    }
    uspace.map_alloc(
        VM_ENTRY.into(),
        PAGE_SIZE_4K,
        MappingFlags::READ | MappingFlags::EXECUTE | MappingFlags::USER,
        true,
    )?;
    uspace.write(VM_ENTRY.into(), &image[..length])?;
    Ok(())
}
