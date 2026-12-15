//! M0 compute self-test: dispatch out[i] = i*i, verify on CPU. HARDWARE-ONLY.
//!
//! The actual compute kernel (`sqr_i32.valhallblob`) must be staged in
//! `assets/mali/shaders/` before this path becomes reachable — `blobs::is_stub()`
//! guards the entry point and returns `FirmwareAbsent` when blobs are absent.
//!
//! Hardware-iteration gaps are marked with `// HARDWARE-ITERATION:` anchors;
//! see the comments for what must be finalised on-silicon.
//!
//! HARDWARE-UNVERIFIED — acceptance criterion is a boot banner on an Orange Pi 5.
#![cfg(target_os = "none")]

use super::{csf, desc, mem, power::MaliError};

/// Number of output elements for the self-test (out[i] = i*i, i in 0..N).
pub const N: usize = 256;

/// Run the M0 compute self-test.
///
/// Allocates four buffer objects (shader code, result, ring, iface), copies the
/// shader bytes, builds a minimal command stream via [`csf::CsBuilder`], submits
/// it through a [`csf::Queue`], waits for completion, then verifies `out[i] == i*i`
/// for every element.
///
/// # Errors
/// - `FirmwareAbsent` — stub sentinel is active (no real blobs staged).
/// - `FirmwareBad`    — BO allocation failed (likely VA window exhausted).
/// - `CsTimeout`      — ring submission or firmware drain timed out.
/// - `SelfTestMismatch` — readback didn't match `i*i`.
///
/// # Hardware-iteration notes
/// The command stream built here is a minimal M0 scaffold.  The exact CS encoding
/// for RUN_COMPUTE and the descriptor/BO wiring must be validated against a
/// panthor + pandecode capture on real hardware and iterated via the
/// `GPU_FAULT_STATUS` / `AS_FAULTSTATUS` dump printed by `mali::init` on failure.
pub fn run_selftest(base: usize, va: &mut mem::GpuVaAllocator) -> Result<(), MaliError> {
    // Guard: refuse to run without real firmware blobs.
    if super::blobs::is_stub() {
        return Err(MaliError::FirmwareAbsent);
    }

    // Obtain the compiled shader blob.
    let shader = super::blobs::shader("sqr_i32").ok_or(MaliError::FirmwareAbsent)?;

    // ── BO allocation ─────────────────────────────────────────────────────────
    // Four BOs: shader code, output result buffer, CS ring, iface page.
    // alloc_bo() calls rknpu::mem::alloc_coherent + GPU-VA bump.
    // HARDWARE-ITERATION: each BO's gpu_va→pa mapping must be installed in AS0
    // via mmu::block_desc + program_as0 before the GPU can access it.
    let code_bo = mem::alloc_bo(va, shader.len()).ok_or(MaliError::FirmwareBad)?;
    let out_bo = mem::alloc_bo(va, N * 4).ok_or(MaliError::FirmwareBad)?;
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    // QIF is TWO 4 KiB pages per panthor_fw_alloc_queue_iface_mem: input half
    // (insert) on page 0, output half (extract) on page 1 — csf::wait_idle reads
    // output.extract at iface + 0x1000.
    let iface_bo = mem::alloc_bo(va, 0x2000).ok_or(MaliError::FirmwareBad)?;

    // ── Copy shader into code BO + zero output ────────────────────────────────
    unsafe {
        core::ptr::copy_nonoverlapping(shader.as_ptr(), code_bo.cpu_va as *mut u8, shader.len());
        core::ptr::write_bytes(out_bo.cpu_va as *mut u8, 0, N * 4);
    }

    // ── Descriptor scaffold ───────────────────────────────────────────────────
    // Pack ShaderProgramDesc + ComputeDesc; consumed by the CS (see below).
    // HARDWARE-ITERATION: pack descriptors into dedicated BOs and reference them
    // from the CS via their gpu_va (v10.xml field layout — use desc::pack_shader_program
    // + desc::pack_compute into per-descriptor BOs, then point RUN_COMPUTE at the
    // ComputeDesc gpu_va per the Mesa cs_builder.h `cs_run_compute` call sequence).
    let sp = desc::ShaderProgramDesc {
        code_gpu_va: code_bo.gpu_va,
        reg_count: 8,
    };
    let cd = desc::ComputeDesc {
        shader_program_gpu_va: code_bo.gpu_va, // HARDWARE-ITERATION: use SP BO gpu_va
        workgroup_size: [N as u16, 1, 1],
        workgroup_count: [1, 1, 1],
    };
    // Suppress unused-variable warnings; descriptors are referenced by CS in full impl.
    let _ = (&sp, &cd);

    // ── Build command stream ──────────────────────────────────────────────────
    // M0 scaffold: load output base address into a CS register, dispatch compute,
    // signal completion.
    // HARDWARE-ITERATION: wire the full CS sequence per panthor_sched.c / cs_builder.h:
    //   1. SET_RUN_MODE (VERTEX_COMPUTE or COMPUTE_ONLY).
    //   2. MOVE the ComputeDesc gpu_va into the SRT register (r40 is provisional).
    //   3. RUN_COMPUTE with the correct SRT register encoding.
    //   4. EVADD on the completion event register.
    // Confirm opcode encodings against the icecream95 CSF ISA + Mesa cs_builder.h.
    let mut words = [0u64; 8];
    let mut cs = csf::CsBuilder::new(&mut words);
    cs.mov(0x40, out_bo.gpu_va); // r40 = output base (provisional)
                                 // RUN_COMPUTE(task_increment, task_axis=X, srt/spd/tsd/fau selects all 0). Provisional
                                 // dispatch params; the real compute-clear path (build_compute_clear_cs) sets the COMPUTE
                                 // SR WG_SIZE/JOB_SIZE registers. See docs/superpowers/plans/2026-06-28-mali-compute-fb-fill.md.
    cs.run_compute(1, 0, 0, 0, 0, 0);
    cs.evadd(0x40, 1); // completion seqno increment (provisional)
    let n = cs.len();

    // ── Build queue + submit ──────────────────────────────────────────────────
    let mut q = csf::Queue {
        ring_bo,
        iface_bo,
        ring: csf::Ring {
            size_bytes: 4096,
            insert: 0,
            extract: 0,
        },
        doorbell_id: 1,
    };
    csf::submit(base, &mut q, &words[..n])?;
    csf::wait_idle(base, &mut q)?;

    // ── Verify out[i] == i*i ──────────────────────────────────────────────────
    // SAFETY: out_bo.cpu_va is the CPU virtual address of the N*4-byte coherent
    // region; the buffer is alive because its DmaBuffer was leaked in alloc_bo.
    let out = unsafe { core::slice::from_raw_parts(out_bo.cpu_va as *const u32, N) };
    for i in 0..N {
        if out[i] != (i as u32).wrapping_mul(i as u32) {
            return Err(MaliError::SelfTestMismatch);
        }
    }
    Ok(())
}
