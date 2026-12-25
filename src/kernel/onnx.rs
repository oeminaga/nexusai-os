use crate::drivers;
use crate::drivers::npu::NpuDevice;
use crate::kernel;

const ONNX_MODEL_MAX_BYTES: usize = 16 * 1024;
const MAX_GRAPH_RECURSION_DEPTH: usize = 8;
pub const INSPECT_OP_MAX_NAME: usize = 32;

/// Hard FFI cap on raw inference input length (bytes).  The Rust-side ONNX
/// runtime never copies more than this many bytes from a foreign pointer
/// before running validation; `python.rs` enforces it at every entry point so
/// a hostile `MicroPython` caller cannot pass an oversized `input_len` and turn
/// `slice::from_raw_parts` into an OOB read.
pub const ONNX_FFI_INPUT_MAX: usize = 16 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Global inference precision setting (INT4/INT8/INT16/FP16 hybrid)
// ---------------------------------------------------------------------------

static mut INFERENCE_PRECISION: drivers::npu::TensorPrecision =
    drivers::npu::TensorPrecision::DEFAULT;

/// Set the precision used for subsequent NPU inference dispatches.
pub fn set_inference_precision(prec: drivers::npu::TensorPrecision) {
    // Safety: single-threaded cooperative kernel — inference-precision static only set from the CLI path.
    unsafe {
        INFERENCE_PRECISION = prec;
    }
}

/// Get the current inference precision setting.
pub fn get_inference_precision() -> drivers::npu::TensorPrecision {
    // Safety: single-threaded cooperative kernel — inference-precision static only set from the CLI path.
    unsafe { INFERENCE_PRECISION }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum OpPlacement {
    Cpu,
    Npu,
}

#[derive(Copy, Clone)]
pub struct OpAssignment {
    pub name: [u8; INSPECT_OP_MAX_NAME],
    pub name_len: u8,
    pub placement: OpPlacement,
}

impl OpAssignment {
    pub const fn empty() -> Self {
        Self {
            name: [0; INSPECT_OP_MAX_NAME],
            name_len: 0,
            placement: OpPlacement::Cpu,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum QuantDtype {
    Int4,
    Int8,
    Int16,
    Fp16,
    Fp32,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum ModelFormat {
    Onnx,
    Ort,
    Unknown,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum ExecutionBackend {
    CpuOnly,
    NpuOnly,
    Hybrid,
}

#[derive(Copy, Clone)]
pub struct ModelSummary {
    pub format: ModelFormat,
    pub total_ops: u32,
    pub npu_supported_ops: u32,
    pub cpu_fallback_ops: u32,
    pub quant_dtype: QuantDtype,
}

#[derive(Copy, Clone)]
pub struct InferenceOutcome {
    pub backend: ExecutionBackend,
    pub npu_job_id: u32,
    pub output_len: usize,
    pub npu_supported_ops: u32,
    pub cpu_fallback_ops: u32,
    pub quant_dtype: QuantDtype,
}

#[derive(Copy, Clone, PartialEq, Eq)]
pub enum OnnxError {
    PathNotFound,
    ModelReadFailed,
    ModelTooLarge,
    InvalidModel,
    NpuSubmitFailed,
    NpuCompletionFailed,
    ModelCacheFull,
}

pub fn inspect_model_path(path: &str) -> Result<ModelSummary, OnnxError> {
    let mut model = [0u8; ONNX_MODEL_MAX_BYTES];
    let len = read_model(path, &mut model)?;
    inspect_model_bytes(path, &model[..len])
}

pub fn inspect_model_path_verbose(
    path: &str,
    out: &mut [OpAssignment],
) -> Result<(ModelSummary, usize), OnnxError> {
    let mut model = [0u8; ONNX_MODEL_MAX_BYTES];
    let len = read_model(path, &mut model)?;
    inspect_model_bytes_verbose(path, &model[..len], out)
}

pub fn run_model_path(path: &str, input: &[u8]) -> Result<InferenceOutcome, OnnxError> {
    if input.is_empty() {
        return Err(OnnxError::InvalidModel);
    }
    let mut buf = [0u8; ONNX_MODEL_MAX_BYTES];
    let len = read_model(path, &mut buf)?;
    run_model_bytes(path, &buf[..len], input)
}

// ── Model cache (load / close / clear) ───────────────────────────────────────

const MODEL_CACHE_SLOTS: usize = 4;
pub const MODEL_PATH_MAX: usize = 256;

struct CachedModel {
    active: bool,
    path: [u8; MODEL_PATH_MAX],
    path_len: usize,
    data: [u8; ONNX_MODEL_MAX_BYTES],
    data_len: usize,
}

impl CachedModel {
    const fn empty() -> Self {
        Self {
            active: false,
            path: [0; MODEL_PATH_MAX],
            path_len: 0,
            data: [0; ONNX_MODEL_MAX_BYTES],
            data_len: 0,
        }
    }
}

static mut MODEL_CACHE: [CachedModel; MODEL_CACHE_SLOTS] = [
    CachedModel::empty(),
    CachedModel::empty(),
    CachedModel::empty(),
    CachedModel::empty(),
];

/// Load a model file into the cache and return its handle (0-3).
/// If the model is already cached its existing handle is returned without
/// re-reading from disk.
pub fn load_model(path: &str) -> Result<usize, OnnxError> {
    // Safety: single-threaded cooperative kernel — the model cache is only driven from the sequential model-session path.
    let cache = unsafe { &mut MODEL_CACHE };
    // A rule set after the model was loaded counts as well.
    if !kernel::fs_acl::read_allowed(path) {
        return Err(OnnxError::PathNotFound);
    }
    // Return existing slot if the same path is already loaded.
    for (i, slot) in cache.iter().enumerate() {
        if slot.active && &slot.path[..slot.path_len] == path.as_bytes() {
            return Ok(i);
        }
    }
    // Find a free slot.
    let idx = cache
        .iter()
        .position(|s| !s.active)
        .ok_or(OnnxError::ModelCacheFull)?;
    let slot = &mut cache[idx];
    let len = read_model(path, &mut slot.data)?;
    slot.data_len = len;
    let plen = path.len().min(MODEL_PATH_MAX);
    slot.path[..plen].copy_from_slice(&path.as_bytes()[..plen]);
    slot.path_len = plen;
    slot.active = true;
    Ok(idx)
}

/// Release a previously loaded model by handle.
/// Returns `true` if the slot was active and has been freed.
pub fn close_model(handle: usize) -> bool {
    if handle >= MODEL_CACHE_SLOTS {
        return false;
    }
    // Safety: single-threaded cooperative kernel — model cache (see load_model).
    let cache = unsafe { &mut MODEL_CACHE };
    if !cache[handle].active {
        return false;
    }
    cache[handle].active = false;
    cache[handle].path_len = 0;
    cache[handle].data_len = 0;
    true
}

/// Release all loaded models.  Returns the number of slots that were active.
pub fn clear_all() -> usize {
    // Safety: single-threaded cooperative kernel — model cache (see load_model).
    let cache = unsafe { &mut MODEL_CACHE };
    let mut count = 0;
    for slot in cache.iter_mut() {
        if slot.active {
            slot.active = false;
            slot.path_len = 0;
            slot.data_len = 0;
            count += 1;
        }
    }
    count
}

/// Run inference on a previously loaded model without re-reading from disk.
pub fn run_model_handle(handle: usize, input: &[u8]) -> Result<InferenceOutcome, OnnxError> {
    if input.is_empty() {
        return Err(OnnxError::InvalidModel);
    }
    if handle >= MODEL_CACHE_SLOTS {
        return Err(OnnxError::PathNotFound);
    }
    // Safety: single-threaded cooperative kernel — model cache (see load_model).
    let cache = unsafe { &MODEL_CACHE };
    if !cache[handle].active {
        return Err(OnnxError::PathNotFound);
    }
    let slot = &cache[handle];
    let path_str =
        core::str::from_utf8(&slot.path[..slot.path_len]).map_err(|_| OnnxError::InvalidModel)?;
    run_model_bytes(path_str, &slot.data[..slot.data_len], input)
}

// ── Core inference dispatcher (shared by path and handle variants) ───────────

fn run_model_bytes(path: &str, model: &[u8], input: &[u8]) -> Result<InferenceOutcome, OnnxError> {
    let summary = inspect_model_bytes(path, model)?;

    let mut backend = if summary.npu_supported_ops == 0 {
        ExecutionBackend::CpuOnly
    } else if summary.cpu_fallback_ops == 0 {
        ExecutionBackend::NpuOnly
    } else {
        ExecutionBackend::Hybrid
    };

    let mut npu_job_id = 0u32;
    let mut npu_output_len = 0usize;

    if summary.npu_supported_ops > 0 {
        // Borrow the kernel-wide NPU backend instead of minting a fresh
        // `NpuBackend::auto_select()`. Per-call instances would each own a
        // private software queue but share the global IRQ flag
        // (`NPU_IRQ_PENDING`) and inflight-job atomics, which lets the engine's
        // long-lived backend and ONNX's transient backend race-clobber each
        // other's completion state. `with_global_backend` serialises both
        // through one `NpuBackend` guarded by `BACKEND_LOCK`.
        enum NpuOutcome {
            Completed { job_id: u32, output_len: usize },
            FallbackToCpu,
            Fatal(OnnxError),
        }

        let outcome = drivers::npu::with_global_backend(|npu| match npu.probe() {
            drivers::npu::NpuState::Ready | drivers::npu::NpuState::Busy => {
                let request = drivers::npu::InferenceRequest {
                    model_id: path,
                    input,
                    precision: get_inference_precision(),
                };
                if npu.submit(request).is_err() {
                    return if summary.cpu_fallback_ops == 0 {
                        NpuOutcome::Fatal(OnnxError::NpuSubmitFailed)
                    } else {
                        NpuOutcome::FallbackToCpu
                    };
                }
                for _ in 0..256 {
                    match npu.poll_complete() {
                        Ok(Some(response)) => {
                            return NpuOutcome::Completed {
                                job_id: response.job_id,
                                output_len: response.output_len,
                            };
                        }
                        Ok(None) => {
                            // Park the core until the NPU IRQ handler
                            // (`drivers::npu::signal_irq_completion`) raises
                            // an event with `sev`.
                            crate::arch::aarch64::wait_for_event();
                        }
                        Err(()) => {
                            return if summary.cpu_fallback_ops == 0 {
                                NpuOutcome::Fatal(OnnxError::NpuCompletionFailed)
                            } else {
                                NpuOutcome::FallbackToCpu
                            };
                        }
                    }
                }
                if summary.cpu_fallback_ops == 0 {
                    NpuOutcome::Fatal(OnnxError::NpuCompletionFailed)
                } else {
                    NpuOutcome::FallbackToCpu
                }
            }
            drivers::npu::NpuState::Fault | drivers::npu::NpuState::Unsupported => {
                if summary.cpu_fallback_ops == 0 {
                    NpuOutcome::Fatal(OnnxError::NpuSubmitFailed)
                } else {
                    NpuOutcome::FallbackToCpu
                }
            }
        });

        match outcome {
            NpuOutcome::Completed { job_id, output_len } => {
                npu_job_id = job_id;
                npu_output_len = output_len;
            }
            NpuOutcome::FallbackToCpu => {
                backend = ExecutionBackend::CpuOnly;
            }
            NpuOutcome::Fatal(err) => return Err(err),
        }
    }

    let cpu_output_len = cpu_fallback_execute(input, summary.cpu_fallback_ops as usize);
    let total_output_len = core::cmp::max(npu_output_len, cpu_output_len);

    Ok(InferenceOutcome {
        backend,
        npu_job_id,
        output_len: total_output_len,
        npu_supported_ops: summary.npu_supported_ops,
        cpu_fallback_ops: summary.cpu_fallback_ops,
        quant_dtype: summary.quant_dtype,
    })
}

fn read_model(path: &str, out: &mut [u8; ONNX_MODEL_MAX_BYTES]) -> Result<usize, OnnxError> {
    match kernel::fs::resolve_path(path) {
        // A closed file is not a model anyone may load (`fs acl`, 2026-12-25).
        Ok(Some(_)) if kernel::fs_acl::read_allowed(path) => {}
        _ => return Err(OnnxError::PathNotFound),
    }

    match kernel::fs::read_file_path(path, out) {
        Ok(len) => Ok(len),
        Err(kernel::fs::FsError::BufferTooSmall) => Err(OnnxError::ModelTooLarge),
        Err(_) => Err(OnnxError::ModelReadFailed),
    }
}

fn inspect_model_bytes(path: &str, bytes: &[u8]) -> Result<ModelSummary, OnnxError> {
    if bytes.is_empty() {
        return Err(OnnxError::InvalidModel);
    }

    let format = detect_model_format(path, bytes);
    let (npu_supported_ops, cpu_fallback_ops) = classify_ops(bytes);
    let total_ops = npu_supported_ops.saturating_add(cpu_fallback_ops);

    // An ONNX/ORT blob with zero ops is structurally invalid — reject it
    // outright so the caller cannot dispatch a "successful" inference on a
    // graph that has nothing to execute.
    if total_ops == 0 {
        return Err(OnnxError::InvalidModel);
    }

    Ok(ModelSummary {
        format,
        total_ops,
        npu_supported_ops,
        cpu_fallback_ops,
        quant_dtype: detect_quant_dtype(bytes),
    })
}

fn inspect_model_bytes_verbose(
    path: &str,
    bytes: &[u8],
    out: &mut [OpAssignment],
) -> Result<(ModelSummary, usize), OnnxError> {
    if bytes.is_empty() {
        return Err(OnnxError::InvalidModel);
    }

    let format = detect_model_format(path, bytes);
    let mut collector = OpCollector::new(out);
    let (npu_supported_ops, cpu_fallback_ops) = classify_ops_with_collector(bytes, &mut collector);
    let total_ops = npu_supported_ops.saturating_add(cpu_fallback_ops);

    if matches!(format, ModelFormat::Unknown) && total_ops == 0 {
        return Err(OnnxError::InvalidModel);
    }

    Ok((
        ModelSummary {
            format,
            total_ops,
            npu_supported_ops,
            cpu_fallback_ops,
            quant_dtype: detect_quant_dtype(bytes),
        },
        collector.count,
    ))
}

// 2026-10-29 (IEC 62304 §5.5.2): extension checks are deliberately
// case-paired (".xml"/".XML") rather than case-folded — the no_std kernel
// has no std::path, and exact pairs keep the match table explicit.
fn detect_model_format(path: &str, bytes: &[u8]) -> ModelFormat {
    #[allow(clippy::case_sensitive_file_extension_comparisons)]
    if path.ends_with(".ort") || bytes.starts_with(b"ORTM") {
        return ModelFormat::Ort;
    }
    #[allow(clippy::case_sensitive_file_extension_comparisons)]
    if path.ends_with(".onnx") || looks_like_onnx_protobuf(bytes) || contains_token(bytes, b"onnx")
    {
        return ModelFormat::Onnx;
    }
    ModelFormat::Unknown
}

fn classify_ops(bytes: &[u8]) -> (u32, u32) {
    let mut sink: [OpAssignment; 0] = [];
    let mut collector = OpCollector::new(&mut sink);
    classify_ops_with_collector(bytes, &mut collector)
}

fn classify_ops_with_collector(bytes: &[u8], collector: &mut OpCollector<'_>) -> (u32, u32) {
    if let Some((npu, cpu)) = classify_ops_from_model_graph(bytes, collector) {
        if npu > 0 || cpu > 0 {
            return (npu, cpu);
        }
    }

    if let Some((npu, cpu)) = classify_ops_generic_field4(bytes, collector) {
        if npu > 0 || cpu > 0 {
            return (npu, cpu);
        }
    }

    fallback_classify_by_tokens(bytes)
}

fn classify_ops_from_model_graph(
    bytes: &[u8],
    collector: &mut OpCollector<'_>,
) -> Option<(u32, u32)> {
    let mut model = ProtoScan::new(bytes);
    while let Some((field, wire)) = model.next_field() {
        if field == 7 && wire == PROTO_WIRE_LEN {
            let graph = model.read_len_delimited()?;
            return classify_ops_from_graph(graph, 0, collector);
        }
        if model.skip_field(wire).is_err() {
            return None;
        }
    }
    None
}

fn classify_ops_generic_field4(
    bytes: &[u8],
    collector: &mut OpCollector<'_>,
) -> Option<(u32, u32)> {
    let mut parser = ProtoScan::new(bytes);
    let mut op_buf = [0u8; 64];
    let mut npu = 0u32;
    let mut cpu = 0u32;

    while let Some((field, wire)) = parser.next_field() {
        if wire == PROTO_WIRE_LEN && field == 4 {
            if let Some(value) = parser.read_len_delimited() {
                if let Some(op) = normalize_op_name(value, &mut op_buf) {
                    if is_npu_preferred_op(op) {
                        npu = npu.saturating_add(1);
                        collector.record(op, OpPlacement::Npu);
                    } else {
                        cpu = cpu.saturating_add(1);
                        collector.record(op, OpPlacement::Cpu);
                    }
                }
            }
        } else if parser.skip_field(wire).is_err() {
            return None;
        }
    }

    Some((npu, cpu))
}

fn classify_ops_from_graph(
    bytes: &[u8],
    depth: usize,
    collector: &mut OpCollector<'_>,
) -> Option<(u32, u32)> {
    if depth > MAX_GRAPH_RECURSION_DEPTH {
        return None;
    }

    let mut graph = ProtoScan::new(bytes);
    let mut npu = 0u32;
    let mut cpu = 0u32;

    while let Some((field, wire)) = graph.next_field() {
        if field == 1 && wire == PROTO_WIRE_LEN {
            let node = graph.read_len_delimited()?;
            if classify_ops_from_node(node, &mut npu, &mut cpu, depth, collector).is_err() {
                return None;
            }
        } else if graph.skip_field(wire).is_err() {
            return None;
        }
    }

    Some((npu, cpu))
}

fn classify_ops_from_node(
    bytes: &[u8],
    npu: &mut u32,
    cpu: &mut u32,
    depth: usize,
    collector: &mut OpCollector<'_>,
) -> Result<(), ()> {
    let mut node = ProtoScan::new(bytes);
    let mut op_buf = [0u8; 64];

    while let Some((field, wire)) = node.next_field() {
        if field == 4 && wire == PROTO_WIRE_LEN {
            let op_type = node.read_len_delimited().ok_or(())?;
            if let Some(op) = normalize_op_name(op_type, &mut op_buf) {
                if is_npu_preferred_op(op) {
                    *npu = npu.saturating_add(1);
                    collector.record(op, OpPlacement::Npu);
                } else {
                    *cpu = cpu.saturating_add(1);
                    collector.record(op, OpPlacement::Cpu);
                }
            }
        } else if field == 5 && wire == PROTO_WIRE_LEN {
            let attribute = node.read_len_delimited().ok_or(())?;
            classify_ops_from_attribute(attribute, npu, cpu, depth + 1, collector)?;
        } else if node.skip_field(wire).is_err() {
            return Err(());
        }
    }

    Ok(())
}

fn classify_ops_from_attribute(
    bytes: &[u8],
    npu: &mut u32,
    cpu: &mut u32,
    depth: usize,
    collector: &mut OpCollector<'_>,
) -> Result<(), ()> {
    if depth > MAX_GRAPH_RECURSION_DEPTH {
        return Ok(());
    }

    let mut attr = ProtoScan::new(bytes);
    while let Some((field, wire)) = attr.next_field() {
        if wire == PROTO_WIRE_LEN && (field == 6 || field == 11) {
            let graph = attr.read_len_delimited().ok_or(())?;
            if let Some((npu_inner, cpu_inner)) = classify_ops_from_graph(graph, depth, collector) {
                *npu = npu.saturating_add(npu_inner);
                *cpu = cpu.saturating_add(cpu_inner);
            }
        } else if attr.skip_field(wire).is_err() {
            return Err(());
        }
    }

    Ok(())
}

struct OpCollector<'a> {
    out: &'a mut [OpAssignment],
    count: usize,
}

impl<'a> OpCollector<'a> {
    fn new(out: &'a mut [OpAssignment]) -> Self {
        Self { out, count: 0 }
    }

    fn record(&mut self, op: &str, placement: OpPlacement) {
        if self.count >= self.out.len() {
            return;
        }

        let bytes = op.as_bytes();
        let len = core::cmp::min(bytes.len(), INSPECT_OP_MAX_NAME);
        let slot = &mut self.out[self.count];
        slot.name = [0; INSPECT_OP_MAX_NAME];
        slot.name[..len].copy_from_slice(&bytes[..len]);
        slot.name_len = len as u8;
        slot.placement = placement;
        self.count += 1;
    }
}

const PROTO_WIRE_VARINT: u8 = 0;
const PROTO_WIRE_FIXED64: u8 = 1;
const PROTO_WIRE_LEN: u8 = 2;
const PROTO_WIRE_FIXED32: u8 = 5;

struct ProtoScan<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl<'a> ProtoScan<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, index: 0 }
    }

    fn next_field(&mut self) -> Option<(u32, u8)> {
        let key = self.read_varint()?;
        if key == 0 {
            return None;
        }
        let field64 = key >> 3;
        if field64 > u64::from(u32::MAX) {
            return None;
        }
        let field = field64 as u32;
        let wire = (key & 0x07) as u8;
        Some((field, wire))
    }

    fn read_len_delimited(&mut self) -> Option<&'a [u8]> {
        let len64 = self.read_varint()?;
        if len64 > usize::MAX as u64 {
            return None;
        }
        let len = len64 as usize;
        let end = self.index.checked_add(len)?;
        if end > self.bytes.len() {
            return None;
        }
        let start = self.index;
        self.index = end;
        Some(&self.bytes[start..end])
    }

    fn skip_field(&mut self, wire: u8) -> Result<(), ()> {
        match wire {
            PROTO_WIRE_VARINT => {
                let _ = self.read_varint().ok_or(())?;
                Ok(())
            }
            PROTO_WIRE_FIXED64 => {
                let end = self.index.checked_add(8).ok_or(())?;
                if end > self.bytes.len() {
                    Err(())
                } else {
                    self.index = end;
                    Ok(())
                }
            }
            PROTO_WIRE_LEN => {
                let len64 = self.read_varint().ok_or(())?;
                if len64 > usize::MAX as u64 {
                    return Err(());
                }
                let len = len64 as usize;
                let end = self.index.checked_add(len).ok_or(())?;
                if end > self.bytes.len() {
                    Err(())
                } else {
                    self.index = end;
                    Ok(())
                }
            }
            PROTO_WIRE_FIXED32 => {
                let end = self.index.checked_add(4).ok_or(())?;
                if end > self.bytes.len() {
                    Err(())
                } else {
                    self.index = end;
                    Ok(())
                }
            }
            _ => Err(()),
        }
    }

    fn read_varint(&mut self) -> Option<u64> {
        let mut value = 0u64;
        for i in 0..10 {
            if self.index >= self.bytes.len() {
                return None;
            }
            let byte = self.bytes[self.index];
            self.index += 1;
            let payload = u64::from(byte & 0x7F);
            if i == 9 {
                if byte & 0x80 != 0 || payload > 1 {
                    return None;
                }
                value |= payload << 63;
                return Some(value);
            }
            value |= payload << ((i as u32) * 7);
            if (byte & 0x80) == 0 {
                return Some(value);
            }
        }
        None
    }
}

fn looks_like_onnx_protobuf(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }

    if bytes[0] != 0x08 {
        return false;
    }

    contains_token(bytes, b"graph")
        || contains_token(bytes, b"op_type")
        || contains_token(bytes, b"ir_version")
}

fn normalize_op_name<'a>(raw: &[u8], out: &'a mut [u8; 64]) -> Option<&'a str> {
    if raw.is_empty() || raw.len() > out.len() {
        return None;
    }

    for (idx, b) in raw.iter().enumerate() {
        let ok = b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-';
        if !ok {
            return None;
        }
        out[idx] = *b;
    }

    core::str::from_utf8(&out[..raw.len()]).ok()
}

fn is_npu_preferred_op(op: &str) -> bool {
    matches!(
        op,
        "Conv"
			| "QLinearConv"
			| "MatMul"
			| "Gemm"
			| "Relu"
			| "Add"
			| "Mul"
			| "AveragePool"
			| "MaxPool"
			// INT4/INT8/INT16 quantized ops — offloaded to NPU hybrid path
			| "QLinearMatMul"
			| "ConvInteger"
			| "MatMulInteger"
			| "QuantizeLinear"
			| "DequantizeLinear"
			| "QAttention"
			| "QEmbedLayerNormalization"
    )
}

/// Detect the dominant quantization data type in a model byte blob.
///
/// Scans for canonical byte tokens in the following priority order:
///   INT4  → presence of "int4" / "INT4" or QDQ-pair markers
///   INT8  → `QLinearConv` / `QLinearMatMul` / `QuantizeLinear` op names
///   INT16 → "int16" / "INT16" annotations
///   FP16  → "float16" / "fp16" annotations
///   FP32  → default fallback
fn detect_quant_dtype(bytes: &[u8]) -> QuantDtype {
    if contains_token(bytes, b"int4") || contains_token(bytes, b"INT4") {
        return QuantDtype::Int4;
    }
    if contains_token(bytes, b"QLinearConv")
        || contains_token(bytes, b"QLinearMatMul")
        || contains_token(bytes, b"ConvInteger")
        || contains_token(bytes, b"MatMulInteger")
    {
        return QuantDtype::Int8;
    }
    if contains_token(bytes, b"int16") || contains_token(bytes, b"INT16") {
        return QuantDtype::Int16;
    }
    if contains_token(bytes, b"float16") || contains_token(bytes, b"fp16") {
        return QuantDtype::Fp16;
    }
    QuantDtype::Fp32
}

fn fallback_classify_by_tokens(bytes: &[u8]) -> (u32, u32) {
    let npu_tokens = [
        b"Conv".as_slice(),
        b"MatMul".as_slice(),
        b"QLinearConv".as_slice(),
        b"Gemm".as_slice(),
        b"Relu".as_slice(),
    ];
    let cpu_tokens = [
        b"Softmax".as_slice(),
        b"LayerNormalization".as_slice(),
        b"Gather".as_slice(),
        b"NonMaxSuppression".as_slice(),
        b"Attention".as_slice(),
    ];

    let mut npu = 0u32;
    for token in npu_tokens {
        if contains_token(bytes, token) {
            npu = npu.saturating_add(1);
        }
    }

    let mut cpu = 0u32;
    for token in cpu_tokens {
        if contains_token(bytes, token) {
            cpu = cpu.saturating_add(1);
        }
    }

    if npu == 0 && cpu == 0 {
        (1, 1)
    } else {
        (npu, cpu)
    }
}

fn contains_token(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }

    for start in 0..=haystack.len() - needle.len() {
        if haystack[start..start + needle.len()] == *needle {
            return true;
        }
    }

    false
}

fn cpu_fallback_execute(input: &[u8], fallback_ops: usize) -> usize {
    if fallback_ops == 0 {
        return 0;
    }

    let mut checksum = 0u32;
    for byte in input {
        checksum = checksum
            .wrapping_mul(16_777_619)
            .wrapping_add(u32::from(*byte));
    }

    let mut rounds = fallback_ops;
    while rounds > 0 {
        checksum = checksum.rotate_left(5).wrapping_add(0x9E37_79B9);
        rounds -= 1;
    }

    ((checksum as usize) & 0x3F) + 1
}
