"""
test_onnx.py - Python <-> ONNX engine bridge

These tests verify the 'onnx' native module registered by the NexusAI OS
MicroPython port (micropython_port/edgeos_mp.c).  The module is only
available inside the kernel build; on the Unix test host it is absent,
so the test skips gracefully.

On-kernel usage:
    import onnx
    result = onnx.run("/models/test_abs.onnx", b"\x01\x02\x03\x04")
    info   = onnx.inspect("/models/test_abs.onnx")
"""

try:
    import onnx

    # ── Module shape ──────────────────────────────────────────────────────────
    assert callable(onnx.run),          "onnx.run must be callable"
    assert callable(onnx.inspect),      "onnx.inspect must be callable"
    assert callable(onnx.run_verbose),  "onnx.run_verbose must be callable"
    assert callable(onnx.npu_stats),    "onnx.npu_stats must be callable"
    assert callable(onnx.backend_name), "onnx.backend_name must be callable"
    assert callable(onnx.load),         "onnx.load must be callable"
    assert callable(onnx.close),        "onnx.close must be callable"
    assert callable(onnx.clear),        "onnx.clear must be callable"
    assert callable(onnx.run_handle),   "onnx.run_handle must be callable"

    MODEL = "/models/test_abs.onnx"
    INPUT = b"\x01\x02\x03\x04"

    # ── onnx.inspect ─────────────────────────────────────────────────────────
    info = onnx.inspect(MODEL)
    assert isinstance(info, dict),          "inspect must return a dict"
    assert "total_ops" in info,             "missing total_ops key"
    assert "npu_ops"   in info,             "missing npu_ops key"
    assert isinstance(info["total_ops"], int), "total_ops must be int"
    assert isinstance(info["npu_ops"],   int), "npu_ops must be int"
    assert info["total_ops"] >= 0,          "total_ops must be non-negative"
    assert info["npu_ops"]   >= 0,          "npu_ops must be non-negative"
    assert info["npu_ops"] <= info["total_ops"], "npu_ops cannot exceed total_ops"

    # ── onnx.run ──────────────────────────────────────────────────────────────
    result = onnx.run(MODEL, INPUT)
    assert isinstance(result, dict),            "run must return a dict"
    assert "backend"    in result,              "missing backend key"
    assert "output_len" in result,              "missing output_len key"
    assert isinstance(result["backend"],    int), "backend must be int"
    assert isinstance(result["output_len"], int), "output_len must be int"
    assert result["backend"] in (0, 1, 2),  "backend: 0=cpu 1=npu 2=hybrid"
    assert result["output_len"] > 0,        "output_len must be positive"

    # ── onnx.run_verbose ──────────────────────────────────────────────────────
    vr = onnx.run_verbose(MODEL, INPUT)
    assert isinstance(vr, dict),               "run_verbose must return a dict"
    for key in ("backend", "output_len", "npu_job_id", "npu_ops", "cpu_ops"):
        assert key in vr,                      f"run_verbose missing key: {key}"
        assert isinstance(vr[key], int),       f"run_verbose[{key}] must be int"
    assert vr["backend"] in (0, 1, 2),         "run_verbose backend: 0=cpu 1=npu 2=hybrid"
    assert vr["output_len"] > 0,               "run_verbose output_len must be positive"
    assert vr["npu_job_id"] >= 0,              "npu_job_id must be non-negative"
    assert vr["npu_ops"]    >= 0,              "npu_ops must be non-negative"
    assert vr["cpu_ops"]    >= 0,              "cpu_ops must be non-negative"
    # Consistency with plain run
    assert vr["backend"]    == result["backend"],    "run_verbose backend must match run"
    assert vr["output_len"] == result["output_len"], "run_verbose output_len must match run"

    # ── onnx.npu_stats ────────────────────────────────────────────────────────
    stats = onnx.npu_stats()
    assert isinstance(stats, dict),            "npu_stats must return a dict"
    for key in ("queue_depth", "queue_drops", "inflight_job_id"):
        assert key in stats,                   f"npu_stats missing key: {key}"
        assert isinstance(stats[key], int),    f"npu_stats[{key}] must be int"
        assert stats[key] >= 0,                f"npu_stats[{key}] must be non-negative"

    # ── onnx.backend_name ─────────────────────────────────────────────────────
    name = onnx.backend_name()
    assert isinstance(name, str),              "backend_name must return a str"
    assert len(name) > 0,                      "backend_name must be non-empty"
    VALID_BACKENDS = ("rk3588-mmio", "hailo-mmio-bridge", "ethos-u-mmio",
                      "nvidia-nvdla-mmio", "vendor-fw-mailbox", "stub-cpu")
    assert name in VALID_BACKENDS, f"unexpected backend_name: {name!r}"

    # ── onnx.load / run_handle / close / clear ────────────────────────────────
    handle = onnx.load(MODEL)
    assert isinstance(handle, int),         "load must return an int handle"
    assert 0 <= handle <= 3,                "handle must be 0-3"

    # Loading the same path again must return the same handle (cache hit)
    handle2 = onnx.load(MODEL)
    assert handle2 == handle,               "second load of same path must hit cache"

    # run_handle must give same result as run
    hr = onnx.run_handle(handle, INPUT)
    assert isinstance(hr, dict),            "run_handle must return a dict"
    assert "backend"    in hr,              "run_handle missing backend"
    assert "output_len" in hr,              "run_handle missing output_len"
    assert hr["backend"]    == result["backend"],    "run_handle backend must match run"
    assert hr["output_len"] == result["output_len"], "run_handle output_len must match run"

    # close the handle
    onnx.close(handle)
    try:
        onnx.run_handle(handle, INPUT)
        assert False, "run_handle on closed slot must raise RuntimeError"
    except RuntimeError:
        pass  # correct

    # close an invalid handle must raise RuntimeError
    try:
        onnx.close(99)
        assert False, "close(99) must raise RuntimeError"
    except RuntimeError:
        pass

    # close() with no args must be accepted and clear all loaded slots
    onnx.load(MODEL)
    onnx.close()
    try:
        onnx.run_handle(0, INPUT)
        assert False, "run_handle after close() must raise RuntimeError"
    except RuntimeError:
        pass

    # reload and then clear all
    onnx.load(MODEL)
    freed = onnx.clear()
    assert isinstance(freed, int),          "clear must return an int"
    assert freed >= 1,                      "clear must report at least one freed slot"

    # After clear, running a handle must fail
    try:
        onnx.run_handle(0, INPUT)
        assert False, "run_handle after clear must raise RuntimeError"
    except RuntimeError:
        pass

    # ── Error paths ───────────────────────────────────────────────────────────
    for fn_name, fn_args in (
        ("run",         ("/no/such/model.onnx", b"x")),
        ("inspect",     ("/no/such/model.onnx",)),
        ("run_verbose", ("/no/such/model.onnx", b"x")),
        ("load",        ("/no/such/model.onnx",)),
    ):
        try:
            getattr(onnx, fn_name)(*fn_args)
            assert False, f"expected RuntimeError from onnx.{fn_name} for missing model"
        except RuntimeError:
            pass  # correct

    print("PASS: test_onnx")

except ImportError:
    # onnx module is not linked into the Unix test binary — kernel-only.
    print("PASS: test_onnx (skipped: kernel-only module)")
