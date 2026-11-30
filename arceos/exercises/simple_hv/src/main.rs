#![cfg_attr(feature = "axstd", no_std)]
#![cfg_attr(feature = "axstd", no_main)]
#![feature(asm_const)]
#![feature(riscv_ext_intrinsics)]

extern crate alloc;
#[cfg(feature = "axstd")]
extern crate axstd as std;
#[macro_use]
extern crate axlog;

mod csrs;
mod loader;
mod regs;
mod sbi;
mod task;
mod vcpu;

use crate::regs::GprIndex::{self, A0, A1};
use axhal::mem::{phys_to_virt, virt_to_phys, PhysAddr, PAGE_SIZE_4K};
use csrs::defs::hstatus;
use csrs::{RiscvCsrTrait, CSR};
use loader::load_vm_image;
use riscv::register::{scause, sstatus, stval};
use sbi::SbiMessage;
use tock_registers::LocalRegisterCopy;
use vcpu::VmCpuRegisters;
use vcpu::_run_guest;

const VM_ENTRY: usize = 0x8020_0000;
const GUEST_HART_ID: usize = 0x1234;
const GUEST_BOOT_WORD: usize = 0x6688;

// Sv39x4 has an expanded, 16 KiB-aligned root. The guest's low addresses
// use its first 512 entries, with all other guest physical ranges unmapped.
#[repr(align(16384))]
struct GuestRoot([u64; 2048]);
static mut GUEST_ROOT: GuestRoot = GuestRoot([0; 2048]);

#[cfg_attr(feature = "axstd", no_mangle)]
fn main() {
    ax_println!("Hypervisor ...");

    // A new address space for vm.
    let mut uspace = axmm::AddrSpace::new_empty(0.into(), 1 << 38).unwrap();

    // Load vm binary file into address space.
    if let Err(e) = load_vm_image("/sbin/skernel2", &mut uspace) {
        panic!("Cannot load app! {:?}", e);
    }

    // Provide the small boot-data page used by the exercise's guest.
    uspace
        .map_alloc(
            0.into(),
            PAGE_SIZE_4K,
            axhal::paging::MappingFlags::READ | axhal::paging::MappingFlags::USER,
            true,
        )
        .unwrap();
    uspace
        .write(64.into(), &GUEST_BOOT_WORD.to_le_bytes())
        .unwrap();

    // Setup context to prepare to enter guest mode.
    let mut ctx = VmCpuRegisters::default();
    prepare_guest_context(&mut ctx);

    // Setup pagetable for 2nd address mapping.
    let ept_root = uspace.page_table_root();
    prepare_vm_pgtable(ept_root);

    // Keep host timer interrupts pending while the guest trap vector is installed.
    let host_interrupts: usize;
    unsafe { core::arch::asm!("csrrw {saved}, sie, zero", saved = out(reg) host_interrupts) };
    while !run_guest(&mut ctx, &uspace) {}

    // Stop stage-2 translation before dropping the guest's page tables.
    unsafe {
        core::arch::asm!("csrw hgatp, zero");
        core::arch::riscv64::hfence_gvma_all();
        core::arch::asm!("csrw sie, {saved}", saved = in(reg) host_interrupts);
    }
}

fn prepare_vm_pgtable(ept_root: PhysAddr) {
    let root = unsafe { (&raw mut GUEST_ROOT.0).cast::<u8>() };
    unsafe {
        core::ptr::copy_nonoverlapping(phys_to_virt(ept_root).as_ptr(), root, PAGE_SIZE_4K);
    }
    let hgatp = (8usize << 60) | (virt_to_phys((root as usize).into()).as_usize() >> 12);
    unsafe {
        core::arch::asm!(
            "csrw hgatp, {hgatp}",
            hgatp = in(reg) hgatp,
        );
        core::arch::riscv64::hfence_gvma_all();
    }
}

fn run_guest(ctx: &mut VmCpuRegisters, memory: &axmm::AddrSpace) -> bool {
    unsafe {
        _run_guest(ctx);
    }

    vmexit_handler(ctx, memory)
}

fn vmexit_handler(ctx: &mut VmCpuRegisters, memory: &axmm::AddrSpace) -> bool {
    use sbi_spec::legacy::{LEGACY_CONSOLE_GETCHAR, LEGACY_CONSOLE_PUTCHAR, LEGACY_SHUTDOWN};
    use scause::{Exception, Trap};

    let cause = scause::read().cause();
    match cause {
        Trap::Exception(Exception::VirtualSupervisorEnvCall) => {
            let args = ctx.guest_regs.gprs.a_regs();
            let extension = args[7];
            let message = SbiMessage::from_regs(args).ok();
            ax_println!("VmExit Reason: VSuperEcall: {:?}", message);
            match message {
                Some(SbiMessage::Reset(sbi::ResetFunction::Reset {
                    reset_type: sbi::ResetType::Shutdown,
                    ..
                })) => {
                    if extension == LEGACY_SHUTDOWN {
                        assert_eq!(args[0], GUEST_BOOT_WORD);
                        assert_eq!(args[1], GUEST_HART_ID);
                    }
                    ax_println!("Shutdown vm normally!");
                    return true;
                }
                Some(SbiMessage::PutChar(byte)) => {
                    axhal::console::putchar(byte as u8);
                    ctx.guest_regs.gprs.set_reg(A0, 0);
                }
                _ => {
                    let legacy =
                        matches!(extension, LEGACY_CONSOLE_GETCHAR | LEGACY_CONSOLE_PUTCHAR);
                    let error = if legacy {
                        -1
                    } else {
                        sbi::SBI_ERR_NOT_SUPPORTED
                    };
                    ctx.guest_regs.gprs.set_reg(A0, error as usize);
                    if !legacy {
                        ctx.guest_regs.gprs.set_reg(A1, 0);
                    }
                }
            }
            ctx.guest_regs.sepc += 4;
        }
        Trap::Exception(Exception::IllegalInstruction) => {
            let pc = ctx.guest_regs.sepc;
            let mut bytes = [0; 4];
            memory
                .read(pc.into(), &mut bytes)
                .expect("guest instruction is outside mapped memory");
            let instruction = u32::from_le_bytes(bytes);
            // CSRRS rd, mhartid, x0 reads the guest's virtual hart ID.
            if instruction & !(0x1f << 7) != 0xf140_2073 {
                panic!("Unsupported guest instruction {instruction:#x} at {pc:#x}");
            }
            let rd = GprIndex::from_raw((instruction >> 7) & 0x1f).unwrap();
            ctx.guest_regs.gprs.set_reg(rd, GUEST_HART_ID);
            ctx.guest_regs.sepc += 4;
        }
        _ => panic!(
            "Unhandled guest trap: {:?}, sepc: {:#x}, stval: {:#x}",
            cause,
            ctx.guest_regs.sepc,
            stval::read()
        ),
    }
    false
}

fn prepare_guest_context(ctx: &mut VmCpuRegisters) {
    // Set hstatus
    let mut hstatus =
        LocalRegisterCopy::<usize, hstatus::Register>::new(riscv::register::hstatus::read().bits());
    // Set Guest bit in order to return to guest mode.
    hstatus.modify(hstatus::spv::Guest);
    // Set SPVP bit in order to accessing VS-mode memory from HS-mode.
    hstatus.modify(hstatus::spvp::Supervisor);
    CSR.hstatus.write_value(hstatus.get());
    ctx.guest_regs.hstatus = hstatus.get();

    // Set sstatus in guest mode.
    let mut sstatus = sstatus::read();
    sstatus.set_spp(sstatus::SPP::Supervisor);
    ctx.guest_regs.sstatus = sstatus.bits();
    // Return to entry to start vm.
    ctx.guest_regs.sepc = VM_ENTRY;
}
