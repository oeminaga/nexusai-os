# sklearn + skimage Phase 1 — Foundations Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Land the foundation that phases 2–9 build on: `_skaccel` Rust accelerator module skeleton, `scipy.sparse` (CSR/CSC/COO) in MicroPython, RBAC permissions and audit resource strings for ML/imaging operations.

**Architecture:** Mirror the existing `_npaccel` + `numpy.py` pattern. New Rust module `src/kernel/skaccel.rs` exposes hot-path primitives via FFI in `src/kernel/python.rs`. New MicroPython native module `_skaccel` wires those into `nexusai_mp.c`. `scipy.py` gains sparse classes that dispatch to `_skaccel` when present and fall back to pure Python otherwise. RBAC adds `MlInfer`/`MlTrain` permissions and a `Researcher` role.

**Tech Stack:** Rust (no_std kernel), MicroPython 1.22+ (C native modules), Python (pure-Python facades), `cargo test-host` for host tests, pytest-style integration tests under `tests/python/`.

**Spec:** [docs/superpowers/specs/2026-05-10-sklearn-skimage-design.md](../specs/2026-05-10-sklearn-skimage-design.md)

---

## File Structure

This phase creates or modifies the following files:

| File | Action | Responsibility |
|------|--------|----------------|
| `src/kernel/rbac.rs` | Modify | Add `MlInfer` / `MlTrain` permissions; add `Researcher` role; update permission matrix. |
| `src/kernel/skaccel.rs` | Create | Rust hot-path implementations. Phase 1 ships only sparse linear-algebra primitives; later phases append. |
| `src/kernel/mod.rs` | Modify | Register `pub mod skaccel;`. |
| `src/kernel/python.rs` | Modify | Add `nexusai_skaccel_*` FFI entry points (sparse only in phase 1). |
| `micropython_port/nexusai_mp.c` | Modify | Register the `_skaccel` MicroPython native module with sparse functions. |
| `micropython_port/scipy.py` | Modify | Add `sparse` submodule with `coo_matrix`, `csr_matrix`, `csc_matrix`, plus `vstack`/`hstack`/`eye`/`diags`. |
| `tests/kernel_unit_tests.rs` | Modify | Append sparse-primitive tests under `mod skaccel_tests`. |
| `tests/python/test_sparse.py` | Create | End-to-end tests for `scipy.sparse` through MicroPython. |

No file in this phase exceeds ~800 LOC; the largest is `tests/kernel_unit_tests.rs` which is already 8400+ LOC and is structured by appending mods.

---

## Task 1: Add `Researcher` role to the `Role` enum

**Files:**
- Modify: `src/kernel/rbac.rs:9-38` (Role enum + as_str + from_u32)
- Test: `tests/kernel_unit_tests.rs` (new `mod rbac_ml_perm_tests`)

We land the role first because Task 2's permission-matrix update references `Role::Researcher`. Doing them in the other order would briefly leave the branch un-compilable.

- [ ] **Step 1: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[cfg(test)]
mod rbac_ml_perm_tests {
    use nexusai_os::kernel::rbac::Role;

    #[test]
    fn researcher_role_round_trips() {
        let r = Role::from_u32(4);
        assert_eq!(r.as_str(), "Researcher");
        assert!(matches!(r, Role::Researcher));
    }
}
```

- [ ] **Step 2: Run to verify it fails**

```bash
cargo test-host researcher 2>&1 | tail -20
```

Expected: `Role::Researcher` not found.

- [ ] **Step 3: Add the variant to the `Role` enum**

In `src/kernel/rbac.rs:9-16`, insert `Researcher` *before* `None` so its discriminant is stable:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Admin = 0,
    Clinician = 1,
    Patient = 2,
    Auditor = 3,
    Researcher = 4,
    None = 255,
}
```

- [ ] **Step 4: Update `as_str` and `from_u32`**

In the `impl Role` block (lines 18-38), add the new arms:

```rust
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Admin => "Admin",
            Self::Clinician => "Clinician",
            Self::Patient => "Patient",
            Self::Auditor => "Auditor",
            Self::Researcher => "Researcher",
            Self::None => "None",
        }
    }

    pub fn from_u32(val: u32) -> Self {
        match val {
            0 => Self::Admin,
            1 => Self::Clinician,
            2 => Self::Patient,
            3 => Self::Auditor,
            4 => Self::Researcher,
            _ => Self::None,
        }
    }
```

- [ ] **Step 5: Update `PermissionMatrix::permissions_for` to handle the new role**

The matrix currently has no arm for `Role::Researcher`. Without a permission set yet, give it an empty slice for now (Task 2 will fill it in):

In `impl PermissionMatrix { pub fn permissions_for(role: Role) -> &'static [Permission] { match role { ... } } }` (around line 162), add an arm before `Role::None`:

```rust
            Role::Researcher => &[],
```

Likewise for `has_permission` (around line 134), add the arm:

```rust
            Role::Researcher => false,
```

- [ ] **Step 6: Run the test**

```bash
cargo test-host researcher 2>&1 | tail -20
```

Expected: 1 passed.

- [ ] **Step 7: Confirm bare-metal still compiles**

```bash
cargo check 2>&1 | tail -3
```

Expected: `Finished dev`.

- [ ] **Step 8: Commit**

```bash
git add src/kernel/rbac.rs tests/kernel_unit_tests.rs
git commit -m "feat(rbac): add Researcher role"
```

---

## Task 2: Add `MlInfer` and `MlTrain` permissions and wire the matrix

**Files:**
- Modify: `src/kernel/rbac.rs:41-66` (Permission enum), `src/kernel/rbac.rs:68-87` (as_str), `src/kernel/rbac.rs:130-196` (PermissionMatrix)
- Test: `tests/kernel_unit_tests.rs` (extend `mod rbac_ml_perm_tests`)

- [ ] **Step 1: Write the failing tests**

Extend `mod rbac_ml_perm_tests` in `tests/kernel_unit_tests.rs`:

```rust
    use nexusai_os::kernel::rbac::{Permission, PermissionMatrix};

    #[test]
    fn admin_has_ml_perms() {
        assert!(PermissionMatrix::has_permission(Role::Admin, Permission::MlInfer));
        assert!(PermissionMatrix::has_permission(Role::Admin, Permission::MlTrain));
    }

    #[test]
    fn clinician_has_only_infer() {
        assert!(PermissionMatrix::has_permission(Role::Clinician, Permission::MlInfer));
        assert!(!PermissionMatrix::has_permission(Role::Clinician, Permission::MlTrain));
    }

    #[test]
    fn researcher_has_both() {
        assert!(PermissionMatrix::has_permission(Role::Researcher, Permission::MlInfer));
        assert!(PermissionMatrix::has_permission(Role::Researcher, Permission::MlTrain));
    }

    #[test]
    fn patient_has_neither() {
        assert!(!PermissionMatrix::has_permission(Role::Patient, Permission::MlInfer));
        assert!(!PermissionMatrix::has_permission(Role::Patient, Permission::MlTrain));
    }

    #[test]
    fn permission_as_str_round_trip() {
        assert_eq!(Permission::MlInfer.as_str(), "ml_infer");
        assert_eq!(Permission::MlTrain.as_str(), "ml_train");
    }
```

(Move the `use` line up to the top of the `mod` if it's clearer; the existing `use ... Role;` line can be merged.)

- [ ] **Step 2: Run to verify it fails**

```bash
cargo test-host rbac_ml_perm_tests 2>&1 | tail -20
```

Expected: `Permission::MlInfer` / `Permission::MlTrain` not found.

- [ ] **Step 3: Add the new permissions to the enum**

Modify `src/kernel/rbac.rs` (the `pub enum Permission` block, currently around lines 41–66). Append two new variants at the end of the enum so existing `as u8` codes don't shift:

```rust
    // OS Agent — create/remove user-facing tools via the cloud LLM bridge.
    ManageAgents,

    // Machine learning / image processing — gated for sklearn/skimage usage.
    MlInfer,
    MlTrain,
}
```

- [ ] **Step 4: Add `as_str` arms**

In the `impl Permission { pub fn as_str(&self) -> &'static str { match self { ... } } }` block, add the two new arms next to `ManageAgents`:

```rust
            Self::ManageAgents => "manage_agents",
            Self::MlInfer => "ml_infer",
            Self::MlTrain => "ml_train",
```

`step_up_code` already has a wildcard `_ => 0xFF` arm, so no MFA gating is added for ML — confirm with:

```bash
grep -n '_ => 0xFF' /path/to/nexusai-os/src/kernel/rbac.rs
```

Expected: at least one match.

- [ ] **Step 5: Update the role-permission matrix**

Replace the `has_permission` body so each role gets its ML permissions:

```rust
    pub fn has_permission(role: Role, perm: Permission) -> bool {
        match role {
            Role::Admin => true, // Admin has all permissions

            Role::Clinician => matches!(
                perm,
                Permission::ReadPatientData
                    | Permission::WritePatientData
                    | Permission::ExportPatientData
                    | Permission::ViewConfig
                    | Permission::ViewAuditLog
                    | Permission::MlInfer
            ),

            Role::Researcher => matches!(
                perm,
                Permission::ReadPatientData
                    | Permission::ViewConfig
                    | Permission::MlInfer
                    | Permission::MlTrain
            ),

            Role::Patient => matches!(
                perm,
                Permission::ReadPatientData | Permission::ExportPatientData
            ),

            Role::Auditor => matches!(
                perm,
                Permission::ViewAuditLog | Permission::ViewComplianceReports
            ),

            Role::None => false, // No permissions
        }
    }
```

- [ ] **Step 6: Update `permissions_for`**

Replace the per-role arrays so the new perms appear:

```rust
            Role::Admin => &[
                Permission::ReadPatientData,
                Permission::WritePatientData,
                Permission::DeletePatientData,
                Permission::ExportPatientData,
                Permission::ViewConfig,
                Permission::ModifyConfig,
                Permission::ManageUsers,
                Permission::ManageWebhooks,
                Permission::ViewAuditLog,
                Permission::ViewComplianceReports,
                Permission::ExportCompliance,
                Permission::RebootSystem,
                Permission::ViewSystemLogs,
                Permission::ManageEncryption,
                Permission::ManageAgents,
                Permission::MlInfer,
                Permission::MlTrain,
            ],

            Role::Clinician => &[
                Permission::ReadPatientData,
                Permission::WritePatientData,
                Permission::ExportPatientData,
                Permission::ViewConfig,
                Permission::ViewAuditLog,
                Permission::MlInfer,
            ],

            Role::Researcher => &[
                Permission::ReadPatientData,
                Permission::ViewConfig,
                Permission::MlInfer,
                Permission::MlTrain,
            ],

            Role::Patient => &[Permission::ReadPatientData, Permission::ExportPatientData],

            Role::Auditor => &[Permission::ViewAuditLog, Permission::ViewComplianceReports],

            Role::None => &[],
        }
    }
```

- [ ] **Step 7: Run the tests**

```bash
cargo test-host rbac_ml_perm_tests 2>&1 | tail -25
```

Expected: 6 tests passed (the original `researcher_role_round_trips` plus the 5 new ones).

- [ ] **Step 8: Run the full host suite**

```bash
cargo test-host 2>&1 | tail -10
```

Expected: previous baseline + 6, no failures.

- [ ] **Step 9: Commit**

```bash
git add src/kernel/rbac.rs tests/kernel_unit_tests.rs
git commit -m "feat(rbac): add MlInfer/MlTrain permissions and wire role matrix"
```

---

## Task 3: Define audit resource constants for ML/imaging

**Files:**
- Modify: `src/kernel/audit.rs` (append to bottom — locate insertion point with `grep -n '^pub const MAX_RESOURCE_BYTES' src/kernel/audit.rs`)
- Test: `tests/kernel_unit_tests.rs` (`mod audit_skaccel_resources_tests`)

These are `&'static str` constants used by both the Rust accelerator and the Python facades when calling `audit_log()`. Centralising them in one place avoids drift.

- [ ] **Step 1: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[cfg(test)]
mod audit_skaccel_resources_tests {
    use nexusai_os::kernel::audit::resources::*;

    #[test]
    fn all_resources_under_64_bytes() {
        for r in &[
            SKLEARN_FIT, SKLEARN_PREDICT, SKLEARN_TRANSFORM,
            SKIMAGE_FILTER, SKIMAGE_SEGMENT, SKIMAGE_REGISTER, SKIMAGE_TRANSFORM,
            SPARSE_OP,
        ] {
            assert!(r.len() <= 64, "{} exceeds 64 bytes", r);
            assert!(!r.is_empty());
        }
    }

    #[test]
    fn resources_are_unique() {
        let resources = [
            SKLEARN_FIT, SKLEARN_PREDICT, SKLEARN_TRANSFORM,
            SKIMAGE_FILTER, SKIMAGE_SEGMENT, SKIMAGE_REGISTER, SKIMAGE_TRANSFORM,
            SPARSE_OP,
        ];
        for i in 0..resources.len() {
            for j in (i + 1)..resources.len() {
                assert_ne!(resources[i], resources[j]);
            }
        }
    }
}
```

- [ ] **Step 2: Run to verify it fails**

```bash
cargo test-host audit_skaccel_resources_tests 2>&1 | tail -10
```

Expected: `audit::resources` module not found.

- [ ] **Step 3: Add the resources sub-module**

Find the end of `src/kernel/audit.rs`:

```bash
tail -1 /path/to/nexusai-os/src/kernel/audit.rs
```

Append:

```rust
/// Audit resource strings used by sklearn/skimage/scipy.sparse code paths.
///
/// Each string is ≤ 64 bytes (`audit::MAX_RESOURCE_BYTES`) and stable —
/// changing one breaks log queries. Add new entries as new phases land;
/// never repurpose an existing string.
pub mod resources {
    pub const SKLEARN_FIT: &str = "sklearn.fit";
    pub const SKLEARN_PREDICT: &str = "sklearn.predict";
    pub const SKLEARN_TRANSFORM: &str = "sklearn.transform";
    pub const SKIMAGE_FILTER: &str = "skimage.filter";
    pub const SKIMAGE_SEGMENT: &str = "skimage.segment";
    pub const SKIMAGE_REGISTER: &str = "skimage.register";
    pub const SKIMAGE_TRANSFORM: &str = "skimage.transform";
    pub const SPARSE_OP: &str = "scipy.sparse.op";
}
```

- [ ] **Step 4: Run to verify it passes**

```bash
cargo test-host audit_skaccel_resources_tests 2>&1 | tail -10
```

Expected: 2 passed.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/audit.rs tests/kernel_unit_tests.rs
git commit -m "feat(audit): add resource strings for sklearn/skimage/sparse"
```

---

## Task 4: Create empty `skaccel.rs` module + register it

**Files:**
- Create: `src/kernel/skaccel.rs`
- Modify: `src/kernel/mod.rs` (find the `pub mod` listing with `grep -n '^pub mod' src/kernel/mod.rs`)
- Test: `tests/kernel_unit_tests.rs` (`mod skaccel_smoke_tests`)

- [ ] **Step 1: Write the failing test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[cfg(test)]
mod skaccel_smoke_tests {
    use nexusai_os::kernel::skaccel;

    #[test]
    fn module_compiles_and_version_is_one() {
        assert_eq!(skaccel::SKACCEL_VERSION, 1);
    }
}
```

- [ ] **Step 2: Run to verify it fails**

```bash
cargo test-host skaccel_smoke_tests 2>&1 | tail -10
```

Expected: unresolved import `nexusai_os::kernel::skaccel`.

- [ ] **Step 3: Create `src/kernel/skaccel.rs`**

```rust
//! Hardware/software accelerator for sklearn/skimage/scipy.sparse hot paths.
//!
//! All functions in this module are pure (no global state) and operate on
//! caller-owned float32/uint8 byte slices. The MicroPython bridge in
//! `src/kernel/python.rs` re-exports them via `nexusai_skaccel_*` FFI.
//!
//! Phase 1 ships sparse linear-algebra primitives only. ML and image
//! primitives land in subsequent phases; each appends a new section below.

#![allow(clippy::needless_range_loop)]

/// ABI version. Bump on incompatible changes to public function signatures.
pub const SKACCEL_VERSION: u32 = 1;

// ─── Sparse: CSR · dense matvec ──────────────────────────────────────────
//
// Computes y = A · x where A is an m×n sparse matrix in Compressed Sparse
// Row format and x is a dense float32 vector of length n. y is a dense
// float32 vector of length m, written by this function.
//
// Inputs:
//   data    — float32, length nnz
//   indices — int32 column indices, length nnz
//   indptr  — int32 row pointers, length m + 1
//   x       — float32 dense vector, length n
// Output:
//   y       — float32 dense vector, length m (caller-allocated, zeroed by us)
//
// Returns Err if any length is inconsistent with the others.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SparseError {
    LengthMismatch,
    OutOfBounds,
}

pub fn csr_dense_matvec(
    data: &[f32],
    indices: &[i32],
    indptr: &[i32],
    x: &[f32],
    y: &mut [f32],
) -> Result<(), SparseError> {
    if data.len() != indices.len() {
        return Err(SparseError::LengthMismatch);
    }
    if indptr.is_empty() {
        return Err(SparseError::LengthMismatch);
    }
    let m = indptr.len() - 1;
    if y.len() != m {
        return Err(SparseError::LengthMismatch);
    }
    let n = x.len();

    for row in 0..m {
        let start = indptr[row] as usize;
        let end = indptr[row + 1] as usize;
        if start > end || end > data.len() {
            return Err(SparseError::OutOfBounds);
        }
        let mut acc = 0.0f32;
        for k in start..end {
            let col = indices[k] as usize;
            if col >= n {
                return Err(SparseError::OutOfBounds);
            }
            acc += data[k] * x[col];
        }
        y[row] = acc;
    }
    Ok(())
}

// ─── Sparse: CSR · dense matmat ──────────────────────────────────────────
//
// Computes Y = A · X where A is m×n CSR and X is n×p dense (row-major).
// Y is m×p dense (row-major), written by this function.

pub fn csr_dense_matmat(
    data: &[f32],
    indices: &[i32],
    indptr: &[i32],
    x: &[f32],
    p: usize,
    y: &mut [f32],
) -> Result<(), SparseError> {
    if data.len() != indices.len() {
        return Err(SparseError::LengthMismatch);
    }
    if indptr.is_empty() {
        return Err(SparseError::LengthMismatch);
    }
    let m = indptr.len() - 1;
    if x.len() % p != 0 {
        return Err(SparseError::LengthMismatch);
    }
    let n = x.len() / p;
    if y.len() != m * p {
        return Err(SparseError::LengthMismatch);
    }

    for row in 0..m {
        let start = indptr[row] as usize;
        let end = indptr[row + 1] as usize;
        if start > end || end > data.len() {
            return Err(SparseError::OutOfBounds);
        }
        let y_row_off = row * p;
        for j in 0..p {
            y[y_row_off + j] = 0.0;
        }
        for k in start..end {
            let col = indices[k] as usize;
            if col >= n {
                return Err(SparseError::OutOfBounds);
            }
            let v = data[k];
            let x_row_off = col * p;
            for j in 0..p {
                y[y_row_off + j] += v * x[x_row_off + j];
            }
        }
    }
    Ok(())
}

// ─── Sparse: COO → CSR conversion ────────────────────────────────────────
//
// Given (row, col, data) triples for an m×n matrix, produce CSR
// (data_out, indices_out, indptr_out). Output buffers must be sized:
//   data_out:    nnz
//   indices_out: nnz
//   indptr_out:  m + 1
//
// Duplicate (row,col) entries are summed.

pub fn coo_to_csr(
    rows: &[i32],
    cols: &[i32],
    data: &[f32],
    m: usize,
    n: usize,
    data_out: &mut [f32],
    indices_out: &mut [i32],
    indptr_out: &mut [i32],
) -> Result<(), SparseError> {
    let nnz = rows.len();
    if cols.len() != nnz || data.len() != nnz {
        return Err(SparseError::LengthMismatch);
    }
    if data_out.len() != nnz || indices_out.len() != nnz {
        return Err(SparseError::LengthMismatch);
    }
    if indptr_out.len() != m + 1 {
        return Err(SparseError::LengthMismatch);
    }

    // Count nnz per row.
    for v in indptr_out.iter_mut() {
        *v = 0;
    }
    for &r in rows {
        if r < 0 || (r as usize) >= m {
            return Err(SparseError::OutOfBounds);
        }
        indptr_out[r as usize + 1] += 1;
    }
    // Cumulative sum.
    for i in 0..m {
        indptr_out[i + 1] += indptr_out[i];
    }

    // Scatter into output, using indptr_out[i+1] as moving cursor (will be restored).
    let mut cursor: alloc::vec::Vec<i32> = indptr_out[..m].to_vec();
    for k in 0..nnz {
        let r = rows[k] as usize;
        let dst = cursor[r] as usize;
        cursor[r] += 1;
        if cols[k] < 0 || (cols[k] as usize) >= n {
            return Err(SparseError::OutOfBounds);
        }
        indices_out[dst] = cols[k];
        data_out[dst] = data[k];
    }
    Ok(())
}
```

Note: `coo_to_csr` uses `alloc::vec::Vec`. The kernel already imports `alloc` crate-wide; if `cargo test-host` errors with "alloc not found", add `extern crate alloc;` at the top of `skaccel.rs`.

- [ ] **Step 4: Register the module**

In `src/kernel/mod.rs`, find an alphabetically-appropriate spot (just after `pub mod sshd;` or wherever modules starting with "s" live):

```bash
grep -n '^pub mod ' /path/to/nexusai-os/src/kernel/mod.rs | head -50
```

Add the line:

```rust
pub mod skaccel;
```

- [ ] **Step 5: Run the smoke test**

```bash
cargo test-host skaccel_smoke_tests 2>&1 | tail -10
```

Expected: 1 passed.

- [ ] **Step 6: Make sure the kernel still compiles for the bare-metal target**

```bash
cargo check 2>&1 | tail -3
```

Expected: `Finished dev` (no errors).

- [ ] **Step 7: Commit**

```bash
git add src/kernel/skaccel.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(skaccel): add skeleton module with CSR matvec/matmat + COO->CSR"
```

---

## Task 5: Add `csr_dense_matvec` host unit test

**Files:**
- Test: `tests/kernel_unit_tests.rs` (`mod skaccel_sparse_tests`)

- [ ] **Step 1: Write the test**

Append to `tests/kernel_unit_tests.rs`:

```rust
#[cfg(test)]
mod skaccel_sparse_tests {
    use nexusai_os::kernel::skaccel;

    /// Reference 3×4 sparse matrix:
    ///     [[1, 0, 2, 0],
    ///      [0, 3, 0, 4],
    ///      [5, 0, 0, 0]]
    fn fixture() -> (Vec<f32>, Vec<i32>, Vec<i32>) {
        let data    = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        let indices = vec![0,   2,   1,   3,   0  ];
        let indptr  = vec![0, 2, 4, 5];
        (data, indices, indptr)
    }

    #[test]
    fn matvec_against_dense_reference() {
        let (data, indices, indptr) = fixture();
        let x = vec![1.0f32, 2.0, 3.0, 4.0];
        let mut y = vec![0.0f32; 3];
        skaccel::csr_dense_matvec(&data, &indices, &indptr, &x, &mut y).unwrap();
        // [[1*1 + 2*3], [3*2 + 4*4], [5*1]]
        assert_eq!(y, vec![7.0, 22.0, 5.0]);
    }

    #[test]
    fn matvec_rejects_length_mismatch() {
        let (data, indices, indptr) = fixture();
        let x = vec![1.0f32, 2.0, 3.0]; // wrong length (should be 4)
        let mut y = vec![0.0f32; 3];
        let err = skaccel::csr_dense_matvec(&data, &indices, &indptr, &x, &mut y).unwrap_err();
        assert_eq!(err, skaccel::SparseError::OutOfBounds);
    }

    #[test]
    fn matmat_against_dense_reference() {
        let (data, indices, indptr) = fixture();
        // X is 4×2 row-major: [[1,2],[3,4],[5,6],[7,8]]
        let x = vec![1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        let mut y = vec![0.0f32; 6]; // 3×2
        skaccel::csr_dense_matmat(&data, &indices, &indptr, &x, 2, &mut y).unwrap();
        // Row 0: 1*[1,2] + 2*[5,6] = [11, 14]
        // Row 1: 3*[3,4] + 4*[7,8] = [37, 44]
        // Row 2: 5*[1,2]            = [5, 10]
        assert_eq!(y, vec![11.0, 14.0, 37.0, 44.0, 5.0, 10.0]);
    }

    #[test]
    fn coo_to_csr_round_trip() {
        // Same matrix as fixture(), but unsorted COO order.
        let rows = vec![2, 0, 1, 0, 1];
        let cols = vec![0, 2, 3, 0, 1];
        let data = vec![5.0f32, 2.0, 4.0, 1.0, 3.0];
        let mut data_out = vec![0.0f32; 5];
        let mut indices_out = vec![0i32; 5];
        let mut indptr_out = vec![0i32; 4];

        skaccel::coo_to_csr(
            &rows, &cols, &data,
            3, 4,
            &mut data_out, &mut indices_out, &mut indptr_out,
        ).unwrap();

        assert_eq!(indptr_out, vec![0, 2, 4, 5]);
        // Use matvec on the produced CSR; if it matches the dense product,
        // the conversion is correct.
        let x = vec![1.0f32, 2.0, 3.0, 4.0];
        let mut y = vec![0.0f32; 3];
        skaccel::csr_dense_matvec(&data_out, &indices_out, &indptr_out, &x, &mut y).unwrap();
        assert_eq!(y, vec![7.0, 22.0, 5.0]);
    }
}
```

- [ ] **Step 2: Run**

```bash
cargo test-host skaccel_sparse_tests 2>&1 | tail -15
```

Expected: 4 passed.

- [ ] **Step 3: Commit**

```bash
git add tests/kernel_unit_tests.rs
git commit -m "test(skaccel): host tests for CSR matvec/matmat + COO->CSR"
```

---

## Task 6: Expose sparse FFI in `python.rs`

**Files:**
- Modify: `src/kernel/python.rs` (append after the `nexusai_np_*` block — locate insertion point with `grep -n '_npaccel.clip_inplace failed' src/kernel/python.rs` then find the end of that function)

- [ ] **Step 1: Locate the insertion point**

```bash
grep -n 'nexusai_np_clip_inplace\|_npaccel.clip_inplace' /path/to/nexusai-os/src/kernel/python.rs | head -5
```

Insert the new FFI block immediately after the closing `}` of the last `nexusai_np_*` function but before any unrelated section.

- [ ] **Step 2: Add the FFI entry points**

```rust
    // ── _skaccel — sklearn/skimage/scipy.sparse hot-path FFI ──────────────
    //
    // Buffer encoding:
    //   - float32 buffers are byte slices of length 4 * count
    //   - int32 buffers are byte slices of length 4 * count
    //   - All entry points return 0 on success and a negative error code on
    //     failure. Output buffers must be pre-allocated and zero-initialised
    //     by the caller; the function may overwrite all bytes.
    //
    // Phase 1 ships only sparse primitives; phases 2-9 append.

    /// CSR · dense matvec.
    /// Returns -1 on length mismatch, -2 on out-of-bounds index.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_csr_dense_matvec(
        data: *const u8,
        data_len: u32,
        indices: *const u8,
        indices_len: u32,
        indptr: *const u8,
        indptr_len: u32,
        x: *const u8,
        x_len: u32,
        y: *mut u8,
        y_len: u32,
    ) -> i32 {
        if data.is_null() || indices.is_null() || indptr.is_null() || x.is_null() || y.is_null() {
            return -1;
        }
        if data_len % 4 != 0 || indices_len % 4 != 0 || indptr_len % 4 != 0
            || x_len % 4 != 0 || y_len % 4 != 0
        {
            return -1;
        }
        let data_s = core::slice::from_raw_parts(data as *const f32, (data_len / 4) as usize);
        let indices_s = core::slice::from_raw_parts(indices as *const i32, (indices_len / 4) as usize);
        let indptr_s = core::slice::from_raw_parts(indptr as *const i32, (indptr_len / 4) as usize);
        let x_s = core::slice::from_raw_parts(x as *const f32, (x_len / 4) as usize);
        let y_s = core::slice::from_raw_parts_mut(y as *mut f32, (y_len / 4) as usize);
        match crate::kernel::skaccel::csr_dense_matvec(data_s, indices_s, indptr_s, x_s, y_s) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// CSR · dense matmat. `p` is the number of columns of X (and Y).
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_csr_dense_matmat(
        data: *const u8, data_len: u32,
        indices: *const u8, indices_len: u32,
        indptr: *const u8, indptr_len: u32,
        x: *const u8, x_len: u32,
        p: u32,
        y: *mut u8, y_len: u32,
    ) -> i32 {
        if data.is_null() || indices.is_null() || indptr.is_null() || x.is_null() || y.is_null() {
            return -1;
        }
        if data_len % 4 != 0 || indices_len % 4 != 0 || indptr_len % 4 != 0
            || x_len % 4 != 0 || y_len % 4 != 0 || p == 0
        {
            return -1;
        }
        let data_s = core::slice::from_raw_parts(data as *const f32, (data_len / 4) as usize);
        let indices_s = core::slice::from_raw_parts(indices as *const i32, (indices_len / 4) as usize);
        let indptr_s = core::slice::from_raw_parts(indptr as *const i32, (indptr_len / 4) as usize);
        let x_s = core::slice::from_raw_parts(x as *const f32, (x_len / 4) as usize);
        let y_s = core::slice::from_raw_parts_mut(y as *mut f32, (y_len / 4) as usize);
        match crate::kernel::skaccel::csr_dense_matmat(data_s, indices_s, indptr_s, x_s, p as usize, y_s) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }

    /// COO triples → CSR. m, n are the matrix shape.
    #[no_mangle]
    pub unsafe extern "C" fn nexusai_skaccel_coo_to_csr(
        rows: *const u8, rows_len: u32,
        cols: *const u8, cols_len: u32,
        data: *const u8, data_len: u32,
        m: u32, n: u32,
        data_out: *mut u8, data_out_len: u32,
        indices_out: *mut u8, indices_out_len: u32,
        indptr_out: *mut u8, indptr_out_len: u32,
    ) -> i32 {
        if rows.is_null() || cols.is_null() || data.is_null()
            || data_out.is_null() || indices_out.is_null() || indptr_out.is_null()
        {
            return -1;
        }
        if rows_len % 4 != 0 || cols_len % 4 != 0 || data_len % 4 != 0
            || data_out_len % 4 != 0 || indices_out_len % 4 != 0 || indptr_out_len % 4 != 0
        {
            return -1;
        }
        let rows_s = core::slice::from_raw_parts(rows as *const i32, (rows_len / 4) as usize);
        let cols_s = core::slice::from_raw_parts(cols as *const i32, (cols_len / 4) as usize);
        let data_s = core::slice::from_raw_parts(data as *const f32, (data_len / 4) as usize);
        let data_o = core::slice::from_raw_parts_mut(data_out as *mut f32, (data_out_len / 4) as usize);
        let indices_o = core::slice::from_raw_parts_mut(indices_out as *mut i32, (indices_out_len / 4) as usize);
        let indptr_o = core::slice::from_raw_parts_mut(indptr_out as *mut i32, (indptr_out_len / 4) as usize);
        match crate::kernel::skaccel::coo_to_csr(
            rows_s, cols_s, data_s,
            m as usize, n as usize,
            data_o, indices_o, indptr_o,
        ) {
            Ok(()) => 0,
            Err(crate::kernel::skaccel::SparseError::LengthMismatch) => -1,
            Err(crate::kernel::skaccel::SparseError::OutOfBounds) => -2,
        }
    }
```

- [ ] **Step 3: Confirm the kernel still compiles**

```bash
cargo check 2>&1 | tail -3
```

Expected: `Finished dev`.

- [ ] **Step 4: Commit**

```bash
git add src/kernel/python.rs
git commit -m "feat(python.rs): expose skaccel sparse FFI to MicroPython bridge"
```

---

## Task 7: Register the `_skaccel` MicroPython native module

**Files:**
- Modify: `micropython_port/nexusai_mp.c` (find a registration spot near other module sections, e.g. just before `_npaccel`'s registration around line 841 or after it).

The registration pattern is exactly the same as `_npaccel` (see `nexusai_mp.c:697-841`). We declare the FFI prototypes, write thin `static mp_obj_t` wrappers that unpack `mp_obj_t` to byte buffers, then assemble a globals dict and register the module.

- [ ] **Step 1: Locate the insertion point**

```bash
grep -n 'MP_REGISTER_MODULE(MP_QSTR__npaccel' /path/to/nexusai-os/micropython_port/nexusai_mp.c
```

Insert the new section *after* that line, before the next module's section.

- [ ] **Step 2: Add the FFI prototypes**

Just below the `_npaccel` registration:

```c
// ─── _skaccel — sklearn/skimage/scipy.sparse hot-path module ─────────────────
//
// Buffer encoding mirrors _npaccel: bytes objects holding contiguous f32/i32.
// Each Rust FFI returns 0 on success or negative on failure; we raise a
// MicroPython RuntimeError on failure so user code can catch it.

extern int32_t nexusai_skaccel_csr_dense_matvec(
    const uint8_t *data, uint32_t data_len,
    const uint8_t *indices, uint32_t indices_len,
    const uint8_t *indptr, uint32_t indptr_len,
    const uint8_t *x, uint32_t x_len,
    uint8_t *y, uint32_t y_len);

extern int32_t nexusai_skaccel_csr_dense_matmat(
    const uint8_t *data, uint32_t data_len,
    const uint8_t *indices, uint32_t indices_len,
    const uint8_t *indptr, uint32_t indptr_len,
    const uint8_t *x, uint32_t x_len,
    uint32_t p,
    uint8_t *y, uint32_t y_len);

extern int32_t nexusai_skaccel_coo_to_csr(
    const uint8_t *rows, uint32_t rows_len,
    const uint8_t *cols, uint32_t cols_len,
    const uint8_t *data, uint32_t data_len,
    uint32_t m, uint32_t n,
    uint8_t *data_out, uint32_t data_out_len,
    uint8_t *indices_out, uint32_t indices_out_len,
    uint8_t *indptr_out, uint32_t indptr_out_len);
```

- [ ] **Step 3: Add the wrapper functions**

```c
// _skaccel.csr_dense_matvec(data, indices, indptr, x, y) -> y  (in-place fill)
static mp_obj_t skaccel_csr_dense_matvec(size_t n_args, const mp_obj_t *args) {
    if (n_args != 5) mp_raise_TypeError(MP_ERROR_TEXT("expected 5 args"));
    mp_buffer_info_t bd, bi, bp, bx, by;
    mp_get_buffer_raise(args[0], &bd, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bi, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bp, MP_BUFFER_READ);
    mp_get_buffer_raise(args[3], &bx, MP_BUFFER_READ);
    mp_get_buffer_raise(args[4], &by, MP_BUFFER_RW);
    int32_t r = nexusai_skaccel_csr_dense_matvec(
        bd.buf, bd.len, bi.buf, bi.len, bp.buf, bp.len,
        bx.buf, bx.len, by.buf, by.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.csr_dense_matvec failed"));
    return args[4];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_csr_dense_matvec_obj, 5, 5, skaccel_csr_dense_matvec);

// _skaccel.csr_dense_matmat(data, indices, indptr, x, p, y) -> y
static mp_obj_t skaccel_csr_dense_matmat(size_t n_args, const mp_obj_t *args) {
    if (n_args != 6) mp_raise_TypeError(MP_ERROR_TEXT("expected 6 args"));
    mp_buffer_info_t bd, bi, bp, bx, by;
    mp_get_buffer_raise(args[0], &bd, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bi, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bp, MP_BUFFER_READ);
    mp_get_buffer_raise(args[3], &bx, MP_BUFFER_READ);
    uint32_t p = (uint32_t) mp_obj_get_int(args[4]);
    mp_get_buffer_raise(args[5], &by, MP_BUFFER_RW);
    int32_t r = nexusai_skaccel_csr_dense_matmat(
        bd.buf, bd.len, bi.buf, bi.len, bp.buf, bp.len,
        bx.buf, bx.len, p, by.buf, by.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.csr_dense_matmat failed"));
    return args[5];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_csr_dense_matmat_obj, 6, 6, skaccel_csr_dense_matmat);

// _skaccel.coo_to_csr(rows, cols, data, m, n, data_out, indices_out, indptr_out) -> indptr_out
static mp_obj_t skaccel_coo_to_csr(size_t n_args, const mp_obj_t *args) {
    if (n_args != 8) mp_raise_TypeError(MP_ERROR_TEXT("expected 8 args"));
    mp_buffer_info_t br, bc, bd, bdo, bio, bpo;
    mp_get_buffer_raise(args[0], &br, MP_BUFFER_READ);
    mp_get_buffer_raise(args[1], &bc, MP_BUFFER_READ);
    mp_get_buffer_raise(args[2], &bd, MP_BUFFER_READ);
    uint32_t m = (uint32_t) mp_obj_get_int(args[3]);
    uint32_t n = (uint32_t) mp_obj_get_int(args[4]);
    mp_get_buffer_raise(args[5], &bdo, MP_BUFFER_RW);
    mp_get_buffer_raise(args[6], &bio, MP_BUFFER_RW);
    mp_get_buffer_raise(args[7], &bpo, MP_BUFFER_RW);
    int32_t r = nexusai_skaccel_coo_to_csr(
        br.buf, br.len, bc.buf, bc.len, bd.buf, bd.len, m, n,
        bdo.buf, bdo.len, bio.buf, bio.len, bpo.buf, bpo.len);
    if (r != 0) mp_raise_msg(&mp_type_RuntimeError,
                             MP_ERROR_TEXT("_skaccel.coo_to_csr failed"));
    return args[7];
}
MP_DEFINE_CONST_FUN_OBJ_VAR_BETWEEN(skaccel_coo_to_csr_obj, 8, 8, skaccel_coo_to_csr);
```

- [ ] **Step 4: Add the globals table and register the module**

```c
static const mp_rom_map_elem_t skaccel_module_globals_table[] = {
    { MP_ROM_QSTR(MP_QSTR___name__),         MP_ROM_QSTR(MP_QSTR__skaccel) },
    { MP_ROM_QSTR(MP_QSTR_csr_dense_matvec), MP_ROM_PTR(&skaccel_csr_dense_matvec_obj) },
    { MP_ROM_QSTR(MP_QSTR_csr_dense_matmat), MP_ROM_PTR(&skaccel_csr_dense_matmat_obj) },
    { MP_ROM_QSTR(MP_QSTR_coo_to_csr),       MP_ROM_PTR(&skaccel_coo_to_csr_obj) },
};
MP_DEFINE_CONST_DICT(skaccel_module_globals, skaccel_module_globals_table);

const mp_obj_module_t mp_module_skaccel = {
    .base    = { &mp_type_module },
    .globals = (mp_obj_dict_t *)&skaccel_module_globals,
};
MP_REGISTER_MODULE(MP_QSTR__skaccel, mp_module_skaccel);
```

- [ ] **Step 5: Confirm the C compiles (this requires the MicroPython build, not `cargo`)**

The MicroPython source is baked into a header via `gen_headers.py`. We'll regenerate after Task 9. For now, just confirm the file edit didn't break something obvious:

```bash
grep -c 'MP_REGISTER_MODULE' /path/to/nexusai-os/micropython_port/nexusai_mp.c
```

Expected: count is one higher than before (use `git diff --stat` to confirm).

- [ ] **Step 6: Commit**

```bash
git add micropython_port/nexusai_mp.c
git commit -m "feat(mp): register _skaccel native module with sparse primitives"
```

---

## Task 8: Add `scipy.sparse` Python facade

**Files:**
- Modify: `micropython_port/scipy.py` (append a new section)

- [ ] **Step 1: Write the integration test (Python)**

Create `tests/python/test_sparse.py`:

```python
"""Tests for scipy.sparse on MicroPython.

These run on the host CPython interpreter via `run_python_tests.sh`,
which loads the MicroPython source files as plain Python modules. The
_skaccel module is unavailable on the host, so the pure-Python
fallback path is what's exercised here.
"""
import sys, os
sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', '..', 'micropython_port'))

import scipy

def test_csr_construct_and_toarray():
    data = [1.0, 2.0, 3.0, 4.0, 5.0]
    indices = [0, 2, 1, 3, 0]
    indptr = [0, 2, 4, 5]
    A = scipy.sparse.csr_matrix((data, indices, indptr), shape=(3, 4))
    assert A.shape == (3, 4)
    assert A.nnz == 5
    dense = A.toarray()
    assert dense == [
        [1.0, 0.0, 2.0, 0.0],
        [0.0, 3.0, 0.0, 4.0],
        [5.0, 0.0, 0.0, 0.0],
    ]

def test_coo_construct_and_to_csr():
    rows = [2, 0, 1, 0, 1]
    cols = [0, 2, 3, 0, 1]
    data = [5.0, 2.0, 4.0, 1.0, 3.0]
    A = scipy.sparse.coo_matrix((data, (rows, cols)), shape=(3, 4))
    csr = A.tocsr()
    assert csr.shape == (3, 4)
    assert csr.toarray() == [
        [1.0, 0.0, 2.0, 0.0],
        [0.0, 3.0, 0.0, 4.0],
        [5.0, 0.0, 0.0, 0.0],
    ]

def test_csr_dot_dense_vector():
    data = [1.0, 2.0, 3.0, 4.0, 5.0]
    indices = [0, 2, 1, 3, 0]
    indptr = [0, 2, 4, 5]
    A = scipy.sparse.csr_matrix((data, indices, indptr), shape=(3, 4))
    y = A.dot([1.0, 2.0, 3.0, 4.0])
    assert y == [7.0, 22.0, 5.0]

def test_csr_dot_dense_matrix():
    data = [1.0, 2.0, 3.0, 4.0, 5.0]
    indices = [0, 2, 1, 3, 0]
    indptr = [0, 2, 4, 5]
    A = scipy.sparse.csr_matrix((data, indices, indptr), shape=(3, 4))
    X = [[1.0, 2.0], [3.0, 4.0], [5.0, 6.0], [7.0, 8.0]]
    Y = A.dot(X)
    assert Y == [[11.0, 14.0], [37.0, 44.0], [5.0, 10.0]]

def test_eye():
    I = scipy.sparse.eye(3)
    assert I.toarray() == [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]

def test_diags():
    D = scipy.sparse.diags([1.0, 2.0, 3.0])
    assert D.toarray() == [[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 3.0]]

if __name__ == '__main__':
    for name, fn in list(globals().items()):
        if name.startswith('test_') and callable(fn):
            fn()
            print(f'  {name} OK')
    print('all sparse tests passed')
```

- [ ] **Step 2: Run, verify it fails**

```bash
python3 /path/to/nexusai-os/tests/python/test_sparse.py 2>&1 | tail -10
```

Expected: `AttributeError: module 'scipy' has no attribute 'sparse'` or similar.

- [ ] **Step 3: Open the existing scipy.py to find the append point**

```bash
tail -20 /path/to/nexusai-os/micropython_port/scipy.py
```

- [ ] **Step 4: Append the `sparse` submodule**

Add to the **end of** `micropython_port/scipy.py`:

```python
# ─── sparse submodule ────────────────────────────────────────────────────────
# Compressed Sparse Row / Column / Coordinate matrices.
# Pure-Python implementation with a try-import _skaccel for hot paths.
# Buffers are plain Python lists; on-device the facades call _skaccel
# with bytes-of-float32 buffers via array.array('f', ...).tobytes().

try:
    import _skaccel as _skacc
    _HAS_SKACCEL = True
except ImportError:
    _skacc = None
    _HAS_SKACCEL = False

try:
    import array as _array
    _HAS_ARRAY = True
except ImportError:
    _array = None
    _HAS_ARRAY = False


def _f32_bytes(seq):
    if _HAS_ARRAY:
        return _array.array('f', [_bfloat(x) for x in seq]).tobytes()
    out = bytearray(4 * _blen(seq))
    # Pure-Python IEEE-754 fallback would go here; for host-test we always
    # have array module. Raise to fail fast if the assumption breaks.
    raise RuntimeError("array module required for _f32_bytes fallback")


def _i32_bytes(seq):
    if _HAS_ARRAY:
        return _array.array('i', [_bint(x) for x in seq]).tobytes()
    raise RuntimeError("array module required for _i32_bytes fallback")


def _bytes_to_f32(buf):
    if _HAS_ARRAY:
        a = _array.array('f')
        a.frombytes(buf if _bisinstance(buf, _bytes) else _bytes(buf))
        return _blist(a)
    raise RuntimeError("array module required for _bytes_to_f32 fallback")


# Shadow Python builtin `bytes` so we can call our own _bytes consistently
_bytes = bytes


class _BaseSparse:
    """Common attribute storage; concrete subclasses fill `data/indices/indptr`."""

    def __init__(self, shape):
        self.shape = shape
        self.dtype = 'float32'

    @property
    def nnz(self):
        return _blen(self.data)


class csr_matrix(_BaseSparse):
    """Compressed Sparse Row matrix.

    Construction:
        csr_matrix((data, indices, indptr), shape=(m, n))
    """
    def __init__(self, arg, shape=None):
        if shape is None:
            raise ValueError("csr_matrix: shape is required")
        data, indices, indptr = arg
        self.data    = _blist(data)
        self.indices = _blist(indices)
        self.indptr  = _blist(indptr)
        super().__init__(shape)

    def toarray(self):
        m, n = self.shape
        out = [[0.0] * n for _ in _brange(m)]
        for row in _brange(m):
            for k in _brange(self.indptr[row], self.indptr[row + 1]):
                out[row][self.indices[k]] = self.data[k]
        return out

    def dot(self, other):
        m, n = self.shape
        # Dense vector
        if _bisinstance(other, _blist) and (_blen(other) == 0 or not _bisinstance(other[0], _blist)):
            if _blen(other) != n:
                raise ValueError("dimension mismatch")
            if _HAS_SKACCEL:
                y = bytearray(4 * m)
                _skacc.csr_dense_matvec(
                    _f32_bytes(self.data),
                    _i32_bytes(self.indices),
                    _i32_bytes(self.indptr),
                    _f32_bytes(other),
                    y,
                )
                return _bytes_to_f32(y)
            # Fallback: pure Python
            out = [0.0] * m
            for row in _brange(m):
                acc = 0.0
                for k in _brange(self.indptr[row], self.indptr[row + 1]):
                    acc += self.data[k] * other[self.indices[k]]
                out[row] = acc
            return out
        # Dense matrix
        if _bisinstance(other, _blist) and _blen(other) > 0 and _bisinstance(other[0], _blist):
            p = _blen(other[0])
            if _blen(other) != n:
                raise ValueError("dimension mismatch")
            flat_x = []
            for row in other:
                flat_x.extend(row)
            if _HAS_SKACCEL:
                y = bytearray(4 * m * p)
                _skacc.csr_dense_matmat(
                    _f32_bytes(self.data),
                    _i32_bytes(self.indices),
                    _i32_bytes(self.indptr),
                    _f32_bytes(flat_x),
                    p,
                    y,
                )
                flat_y = _bytes_to_f32(y)
                return [flat_y[i * p:(i + 1) * p] for i in _brange(m)]
            # Fallback
            out = [[0.0] * p for _ in _brange(m)]
            for row in _brange(m):
                for k in _brange(self.indptr[row], self.indptr[row + 1]):
                    col = self.indices[k]
                    v = self.data[k]
                    for j in _brange(p):
                        out[row][j] += v * other[col][j]
            return out
        raise TypeError("csr_matrix.dot: unsupported operand")

    def __matmul__(self, other):
        return self.dot(other)


class coo_matrix(_BaseSparse):
    """Coordinate-format sparse matrix.

    Construction:
        coo_matrix((data, (rows, cols)), shape=(m, n))
    """
    def __init__(self, arg, shape=None):
        if shape is None:
            raise ValueError("coo_matrix: shape is required")
        data, rc = arg
        rows, cols = rc
        self.data = _blist(data)
        self.row  = _blist(rows)
        self.col  = _blist(cols)
        super().__init__(shape)

    def tocsr(self):
        m, n = self.shape
        nnz = _blen(self.data)
        if _HAS_SKACCEL:
            data_out    = bytearray(4 * nnz)
            indices_out = bytearray(4 * nnz)
            indptr_out  = bytearray(4 * (m + 1))
            _skacc.coo_to_csr(
                _i32_bytes(self.row),
                _i32_bytes(self.col),
                _f32_bytes(self.data),
                m, n,
                data_out, indices_out, indptr_out,
            )
            data    = _bytes_to_f32(data_out)
            # indices/indptr are i32; reuse the array module
            ai = _array.array('i')
            ai.frombytes(_bytes(indices_out))
            ap = _array.array('i')
            ap.frombytes(_bytes(indptr_out))
            return csr_matrix((data, _blist(ai), _blist(ap)), shape=(m, n))
        # Pure-Python fallback (matches the Rust impl's algorithm)
        indptr = [0] * (m + 1)
        for r in self.row:
            indptr[r + 1] += 1
        for i in _brange(m):
            indptr[i + 1] += indptr[i]
        cursor = _blist(indptr[:m])
        data    = [0.0] * nnz
        indices = [0] * nnz
        for k in _brange(nnz):
            r = self.row[k]
            dst = cursor[r]
            cursor[r] = dst + 1
            indices[dst] = self.col[k]
            data[dst]    = self.data[k]
        return csr_matrix((data, indices, indptr), shape=(m, n))

    def toarray(self):
        return self.tocsr().toarray()


class csc_matrix(_BaseSparse):
    """Compressed Sparse Column — implemented as a csr_matrix on the transpose."""
    def __init__(self, arg, shape=None):
        if shape is None:
            raise ValueError("csc_matrix: shape is required")
        data, indices, indptr = arg
        self.data    = _blist(data)
        self.indices = _blist(indices)
        self.indptr  = _blist(indptr)
        super().__init__(shape)

    def toarray(self):
        m, n = self.shape
        out = [[0.0] * n for _ in _brange(m)]
        for col in _brange(n):
            for k in _brange(self.indptr[col], self.indptr[col + 1]):
                out[self.indices[k]][col] = self.data[k]
        return out


def eye(n):
    data    = [1.0] * n
    indices = _blist(_brange(n))
    indptr  = _blist(_brange(n + 1))
    return csr_matrix((data, indices, indptr), shape=(n, n))


def diags(values):
    n = _blen(values)
    data    = _blist(values)
    indices = _blist(_brange(n))
    indptr  = _blist(_brange(n + 1))
    return csr_matrix((data, indices, indptr), shape=(n, n))


def vstack(blocks):
    if not blocks:
        raise ValueError("vstack requires at least one block")
    n = blocks[0].shape[1]
    data, indices, indptr = [], [], [0]
    m_total = 0
    for B in blocks:
        if B.shape[1] != n:
            raise ValueError("vstack: column count mismatch")
        if not _bisinstance(B, csr_matrix):
            raise TypeError("vstack: blocks must be csr_matrix")
        for row in _brange(B.shape[0]):
            for k in _brange(B.indptr[row], B.indptr[row + 1]):
                data.append(B.data[k])
                indices.append(B.indices[k])
            indptr.append(_blen(data))
        m_total += B.shape[0]
    return csr_matrix((data, indices, indptr), shape=(m_total, n))


def hstack(blocks):
    if not blocks:
        raise ValueError("hstack requires at least one block")
    m = blocks[0].shape[0]
    # Build via COO then convert (simpler than direct CSR concatenation).
    rows, cols, data = [], [], []
    col_off = 0
    for B in blocks:
        if B.shape[0] != m:
            raise ValueError("hstack: row count mismatch")
        if not _bisinstance(B, csr_matrix):
            raise TypeError("hstack: blocks must be csr_matrix")
        for row in _brange(B.shape[0]):
            for k in _brange(B.indptr[row], B.indptr[row + 1]):
                rows.append(row)
                cols.append(B.indices[k] + col_off)
                data.append(B.data[k])
        col_off += B.shape[1]
    return coo_matrix((data, (rows, cols)), shape=(m, col_off)).tocsr()


# Build a `sparse` namespace so callers write `scipy.sparse.csr_matrix(...)`.
class _SparseNamespace:
    csr_matrix = csr_matrix
    csc_matrix = csc_matrix
    coo_matrix = coo_matrix
    eye = staticmethod(eye)
    diags = staticmethod(diags)
    vstack = staticmethod(vstack)
    hstack = staticmethod(hstack)

sparse = _SparseNamespace()
```

Note: the existing `scipy.py` already defines `_blist`, `_brange`, `_blen`, `_bisinstance`, `_bint`, `_bfloat`, `_bsum` near the top of the file (lines ~6-19). The new section uses those, so it must appear after them.

- [ ] **Step 5: Run the test**

```bash
python3 /path/to/nexusai-os/tests/python/test_sparse.py 2>&1 | tail -15
```

Expected: 6 `OK` lines and `all sparse tests passed`.

- [ ] **Step 6: Commit**

```bash
git add micropython_port/scipy.py tests/python/test_sparse.py
git commit -m "feat(scipy.sparse): CSR/CSC/COO with _skaccel dispatch + Python fallback"
```

---

## Task 9: Regenerate the embedded MicroPython source header

**Files:**
- Modify: `micropython_port/nexusai_mp_src.h` (regenerated by `gen_headers.py`)

When the kernel runs, it boots a frozen MicroPython that reads its modules from a baked-in C header. After adding `scipy.py` (modified) and registering `_skaccel`, the header must be regenerated.

- [ ] **Step 1: Find the gen-headers invocation**

```bash
grep -n 'gen_headers\|nexusai_mp_src' /path/to/nexusai-os/micropython_port/Makefile /path/to/nexusai-os/micropython_port/gen_headers.py 2>&1 | head -10
```

- [ ] **Step 2: Run the generator**

```bash
cd /path/to/nexusai-os/micropython_port && python3 gen_headers.py ../third_party/micropython_lib
```

Expected: writes a new `nexusai_mp_src.h` (or whichever filename the script produces — confirm with `git status`).

- [ ] **Step 3: Confirm the kernel still compiles**

```bash
cd /path/to/nexusai-os && cargo check 2>&1 | tail -3
```

Expected: `Finished dev`.

- [ ] **Step 4: Commit**

```bash
git add micropython_port/nexusai_mp_src.h micropython_port/scipy.py
git commit -m "build(mp): regenerate frozen-source header after sparse + _skaccel"
```

---

## Task 10: Add `_skaccel` host shim for Python tests

**Files:**
- Create: `tests/python/_skaccel.py`

Pure-Python tests on the host can't call into Rust. Provide a Python shim that mimics the `_skaccel` interface so end-to-end tests can exercise the *with-acceleration* path on the host. (The on-device path already calls real Rust; this shim is for `run_python_tests.sh` only.)

- [ ] **Step 1: Decide host-shim policy**

Two options:

**(a)** Skip the shim. `_skaccel` is unavailable on the host, so all tests run the pure-Python fallback only. The accelerator is exercised only in `cargo test-host` (Rust unit tests directly call `skaccel::*` functions, which is the more meaningful test of the algorithm).

**(b)** Add a host shim that re-implements `_skaccel` in Python, identical to the fallback. This validates the *bridge layer* but not the Rust code.

Choose **(a)**. The `cargo test-host skaccel_sparse_tests` already covers correctness of the Rust algorithms. The Python integration tests cover the facade. The bridge layer is exercised only on-device, where it matters.

No code change needed for this task. Skip to Step 2.

- [ ] **Step 2: Document the policy**

Add a comment to the top of `tests/python/test_sparse.py` (already added in Task 8 as a docstring; confirm it's there):

```bash
head -10 /path/to/nexusai-os/tests/python/test_sparse.py
```

Expected: the docstring includes "_skaccel module is unavailable on the host".

- [ ] **Step 3: Mark task complete (no commit needed)**

---

## Task 11: Run the full host suite + Python suite to confirm green

**Files:** none modified.

- [ ] **Step 1: Run the kernel host tests**

```bash
cargo test-host 2>&1 | tail -20
```

Expected: count is at least the previous baseline + (4 RBAC + 2 audit + 1 skaccel-smoke + 4 skaccel-sparse) = previous + 11 tests, all passing.

- [ ] **Step 2: Run the Python suite**

```bash
bash /path/to/nexusai-os/tests/python/run_python_tests.sh 2>&1 | tail -30
```

Expected: `test_sparse.py` runs without error and prints `all sparse tests passed`. All other tests' status unchanged from before this branch.

- [ ] **Step 3: Confirm bare-metal kernel still builds**

```bash
cargo check 2>&1 | tail -3
```

Expected: `Finished dev`.

- [ ] **Step 4: If everything's green, no further commit. If something's red, do not proceed to Phase 2.**

---

## Phase 1 Acceptance Criteria

All of the following must be true to consider Phase 1 done:

- [ ] `cargo test-host` passes with at least 11 new tests added by this phase.
- [ ] `cargo check` passes (bare-metal target).
- [ ] `tests/python/test_sparse.py` runs end-to-end and reports all tests OK.
- [ ] `Permission::MlInfer`, `Permission::MlTrain`, and `Role::Researcher` exist and are wired into the permission matrix.
- [ ] `audit::resources` module exposes the eight resource constants.
- [ ] `src/kernel/skaccel.rs` exists with `csr_dense_matvec`, `csr_dense_matmat`, `coo_to_csr`, and `SparseError`.
- [ ] `_skaccel` MicroPython native module is registered in `nexusai_mp.c` with three functions.
- [ ] `scipy.sparse.csr_matrix`, `csc_matrix`, `coo_matrix`, `eye`, `diags`, `vstack`, `hstack` are accessible from Python and produce correct results against the reference fixture.

When all are checked, Phase 1 is shippable. Begin Phase 2 (Linear sklearn estimators) by writing a new plan at `docs/superpowers/plans/2026-05-10-sklearn-skimage-phase2-linear.md`.
