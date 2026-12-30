use std::ffi::{CStr, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::{Mutex, OnceLock};

use anyhow::{Result, anyhow};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::core::{PCSTR, w};

const ORT_API_VERSION: u32 = 10;
const ORT_LOGGING_LEVEL_ERROR: c_int = 3;
const ORT_ENABLE_ALL: c_int = 99;
const ORT_ARENA_ALLOCATOR: c_int = 1;
const ORT_MEM_TYPE_DEFAULT: c_int = 0;
const ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT: c_int = 1;

#[derive(Debug, Clone, Copy)]
pub struct SegmentationModelSpec {
    pub input_name: &'static CStr,
    pub output_name: &'static CStr,
    pub width: u32,
    pub height: u32,
}

fn default_intra_op_threads() -> c_int {
    let cores = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4);
    (cores / 2).clamp(2, 8) as c_int
}

// Verified 0-based OrtApi vtable slot indices from onnxruntime_c_api.h v1.17.1.
const SLOT_GET_ERROR_MESSAGE: usize = 2;
const SLOT_CREATE_ENV: usize = 3;
const SLOT_CREATE_SESSION: usize = 7;
const SLOT_RUN: usize = 9;
const SLOT_CREATE_SESSION_OPTIONS: usize = 10;
const SLOT_SET_SESSION_GRAPH_OPT_LEVEL: usize = 23;
const SLOT_SET_INTRA_OP_NUM_THREADS: usize = 24;
const SLOT_CREATE_TENSOR_WITH_DATA_AS_ORT_VALUE: usize = 49;
const SLOT_GET_TENSOR_MUTABLE_DATA: usize = 51;
const SLOT_GET_TENSOR_SHAPE_ELEMENT_COUNT: usize = 64;
const SLOT_GET_TENSOR_TYPE_AND_SHAPE: usize = 65;
const SLOT_CREATE_CPU_MEMORY_INFO: usize = 69;
const SLOT_RELEASE_ENV: usize = 92;
const SLOT_RELEASE_STATUS: usize = 93;
const SLOT_RELEASE_MEMORY_INFO: usize = 94;
const SLOT_RELEASE_SESSION: usize = 95;
const SLOT_RELEASE_VALUE: usize = 96;
const SLOT_RELEASE_TENSOR_TYPE_AND_SHAPE_INFO: usize = 99;
const SLOT_RELEASE_SESSION_OPTIONS: usize = 100;

type OrtGetApiBaseFn = unsafe extern "system" fn() -> *const OrtApiBase;
type GetErrorMessageFn = unsafe extern "system" fn(*const c_void) -> *const c_char;
type CreateEnvFn = unsafe extern "system" fn(c_int, *const c_char, *mut *mut c_void) -> *mut c_void;
type CreateSessionFn =
    unsafe extern "system" fn(*const c_void, *const u16, *const c_void, *mut *mut c_void) -> *mut c_void;
type RunFn = unsafe extern "system" fn(
    *mut c_void,
    *const c_void,
    *const *const c_char,
    *const *const c_void,
    usize,
    *const *const c_char,
    usize,
    *mut *mut c_void,
) -> *mut c_void;
type CreateSessionOptionsFn = unsafe extern "system" fn(*mut *mut c_void) -> *mut c_void;
type SetSessionGraphOptimizationLevelFn = unsafe extern "system" fn(*mut c_void, c_int) -> *mut c_void;
type SetIntraOpNumThreadsFn = unsafe extern "system" fn(*mut c_void, c_int) -> *mut c_void;
type CreateTensorWithDataAsOrtValueFn = unsafe extern "system" fn(
    *const c_void,
    *mut c_void,
    usize,
    *const i64,
    usize,
    c_int,
    *mut *mut c_void,
) -> *mut c_void;
type GetTensorMutableDataFn =
    unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> *mut c_void;
type GetTensorShapeElementCountFn =
    unsafe extern "system" fn(*const c_void, *mut usize) -> *mut c_void;
type GetTensorTypeAndShapeFn =
    unsafe extern "system" fn(*const c_void, *mut *mut c_void) -> *mut c_void;
type CreateCpuMemoryInfoFn =
    unsafe extern "system" fn(c_int, c_int, *mut *mut c_void) -> *mut c_void;
type ReleasePtrFn = unsafe extern "system" fn(*mut c_void);

#[repr(C)]
struct OrtApiBase {
    get_api: Option<unsafe extern "system" fn(u32) -> *const *const c_void>,
    #[allow(dead_code)]
    get_version_string: Option<unsafe extern "system" fn() -> *const c_char>,
}

#[derive(Clone, Copy)]
struct OrtApiFns {
    get_error_message: GetErrorMessageFn,
    create_env: CreateEnvFn,
    create_session: CreateSessionFn,
    run: RunFn,
    create_session_options: CreateSessionOptionsFn,
    set_session_graph_opt_level: SetSessionGraphOptimizationLevelFn,
    set_intra_op_num_threads: SetIntraOpNumThreadsFn,
    create_tensor_with_data_as_ort_value: CreateTensorWithDataAsOrtValueFn,
    get_tensor_mutable_data: GetTensorMutableDataFn,
    get_tensor_shape_element_count: GetTensorShapeElementCountFn,
    get_tensor_type_and_shape: GetTensorTypeAndShapeFn,
    create_cpu_memory_info: CreateCpuMemoryInfoFn,
    release_env: ReleasePtrFn,
    release_status: ReleasePtrFn,
    release_memory_info: ReleasePtrFn,
    release_session: ReleasePtrFn,
    release_value: ReleasePtrFn,
    release_tensor_type_and_shape_info: ReleasePtrFn,
    release_session_options: ReleasePtrFn,
}

impl OrtApiFns {
    /// Resolves and validates all required ONNX Runtime C API vtable entries.
    ///
    /// # Safety
    /// `api` must point to a valid `OrtApi` table for `ORT_API_VERSION >= 10` matching the v1.17.1 layout.
    unsafe fn from_vtable(api: *const *const c_void) -> std::result::Result<Self, String> {
        // SAFETY: Caller guarantees `api` points to a valid `OrtApi` vtable with these slots.
        unsafe {
            Ok(Self {
                get_error_message: vtable_fn(api, SLOT_GET_ERROR_MESSAGE)?,
                create_env: vtable_fn(api, SLOT_CREATE_ENV)?,
                create_session: vtable_fn(api, SLOT_CREATE_SESSION)?,
                run: vtable_fn(api, SLOT_RUN)?,
                create_session_options: vtable_fn(api, SLOT_CREATE_SESSION_OPTIONS)?,
                set_session_graph_opt_level: vtable_fn(api, SLOT_SET_SESSION_GRAPH_OPT_LEVEL)?,
                set_intra_op_num_threads: vtable_fn(api, SLOT_SET_INTRA_OP_NUM_THREADS)?,
                create_tensor_with_data_as_ort_value: vtable_fn(
                    api,
                    SLOT_CREATE_TENSOR_WITH_DATA_AS_ORT_VALUE,
                )?,
                get_tensor_mutable_data: vtable_fn(api, SLOT_GET_TENSOR_MUTABLE_DATA)?,
                get_tensor_shape_element_count: vtable_fn(api, SLOT_GET_TENSOR_SHAPE_ELEMENT_COUNT)?,
                get_tensor_type_and_shape: vtable_fn(api, SLOT_GET_TENSOR_TYPE_AND_SHAPE)?,
                create_cpu_memory_info: vtable_fn(api, SLOT_CREATE_CPU_MEMORY_INFO)?,
                release_env: vtable_fn(api, SLOT_RELEASE_ENV)?,
                release_status: vtable_fn(api, SLOT_RELEASE_STATUS)?,
                release_memory_info: vtable_fn(api, SLOT_RELEASE_MEMORY_INFO)?,
                release_session: vtable_fn(api, SLOT_RELEASE_SESSION)?,
                release_value: vtable_fn(api, SLOT_RELEASE_VALUE)?,
                release_tensor_type_and_shape_info: vtable_fn(
                    api,
                    SLOT_RELEASE_TENSOR_TYPE_AND_SHAPE_INFO,
                )?,
                release_session_options: vtable_fn(api, SLOT_RELEASE_SESSION_OPTIONS)?,
            })
        }
    }
}

/// Reads and transmutes a non-null `extern "system"` function pointer from `OrtApi[index]`.
///
/// # Safety
/// `api` must point to a valid `OrtApi` table with at least `index + 1` entries, and `F` must match slot `index`.
unsafe fn vtable_fn<F: Copy>(
    api: *const *const c_void,
    index: usize,
) -> std::result::Result<F, String> {
    const {
        assert!(std::mem::size_of::<F>() == std::mem::size_of::<*const c_void>());
    }
    if api.is_null() {
        return Err("OrtApi vtable pointer is null".to_string());
    }
    // SAFETY: Caller guarantees `api` points to an `OrtApi` table with slot `index`.
    let slot = unsafe { *api.add(index) };
    if slot.is_null() {
        return Err(format!("OrtApi vtable slot {index} is null"));
    }
    // SAFETY: `slot` is non-null and `F` is a pointer-sized `extern "system"` function pointer matching slot `index`.
    Ok(unsafe { std::mem::transmute_copy::<*const c_void, F>(&slot) })
}

macro_rules! define_ort_guard {
    ($name:ident) => {
        struct $name {
            ptr: *mut c_void,
            release: ReleasePtrFn,
        }

        impl $name {
            fn try_new(ptr: *mut c_void, release: ReleasePtrFn) -> Option<Self> {
                (!ptr.is_null()).then_some(Self { ptr, release })
            }
        }

        impl Drop for $name {
            fn drop(&mut self) {
                if !self.ptr.is_null() {
                    // SAFETY: `self.ptr` is an owned ONNX Runtime object matching `self.release`.
                    unsafe { (self.release)(self.ptr) };
                    self.ptr = ptr::null_mut();
                }
            }
        }
    };
}

define_ort_guard!(OrtEnvGuard);
define_ort_guard!(OrtSessionOptionsGuard);
define_ort_guard!(OrtSessionGuard);
define_ort_guard!(OrtMemoryInfoGuard);
define_ort_guard!(OrtValueGuard);
define_ort_guard!(OrtShapeInfoGuard);

struct OrtStatusGuard<'a> {
    ptr: *mut c_void,
    api: &'a OrtApiFns,
}

impl OrtStatusGuard<'_> {
    fn message(&self) -> String {
        if self.ptr.is_null() {
            return String::new();
        }
        // SAFETY: `self.ptr` is a live `OrtStatus*` owned by this guard.
        let msg_ptr = unsafe { (self.api.get_error_message)(self.ptr.cast_const()) };
        if msg_ptr.is_null() {
            return "Unknown ONNX Runtime error".to_string();
        }
        // SAFETY: `GetErrorMessage` returns a NUL-terminated string valid until `ReleaseStatus`.
        unsafe { CStr::from_ptr(msg_ptr) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for OrtStatusGuard<'_> {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `self.ptr` is an owned non-null `OrtStatus*`.
            unsafe { (self.api.release_status)(self.ptr) };
            self.ptr = ptr::null_mut();
        }
    }
}

struct InputTensorGuard<'a> {
    // Field order guarantees `OrtValueGuard` drops before the borrowed slice lifetime `'a` ends.
    value: OrtValueGuard,
    _data: PhantomData<&'a [f32]>,
}

struct DllModuleGuard(HMODULE);

impl DllModuleGuard {
    fn disarm(&mut self) -> HMODULE {
        std::mem::take(&mut self.0)
    }
}

impl Drop for DllModuleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: `self.0` was loaded by `LoadLibraryW` and initialization failed before transfer.
            let _ = unsafe { FreeLibrary(self.0) };
            self.0 = HMODULE::default();
        }
    }
}

struct OrtRuntime {
    env: OrtEnvGuard,
    api: OrtApiFns,
    _vtable: *const *const c_void,
    _hmod: HMODULE,
}

// SAFETY: `OrtApi` and `OrtEnv` are documented thread-safe in ONNX Runtime, and `_hmod` remains loaded for process lifetime.
unsafe impl Send for OrtRuntime {}
// SAFETY: `OrtApi` and `OrtEnv` support concurrent calls across threads.
unsafe impl Sync for OrtRuntime {}

struct CachedOrtSession {
    model_path: PathBuf,
    session: OrtSessionGuard,
}

// SAFETY: `OrtSession` is safe to retain across threads when serialized under `SESSION_CACHE`.
unsafe impl Send for CachedOrtSession {}

static ORT_RUNTIME: OnceLock<std::result::Result<OrtRuntime, String>> = OnceLock::new();
static SESSION_CACHE: Mutex<Option<CachedOrtSession>> = Mutex::new(None);

fn check_status(api: &OrtApiFns, status: *mut c_void) -> Result<()> {
    if status.is_null() {
        return Ok(());
    }
    let guard = OrtStatusGuard { ptr: status, api };
    Err(anyhow!("{}", guard.message()))
}

fn load_ort_library() -> std::result::Result<HMODULE, String> {
    // SAFETY: Wide string literals are static and NUL-terminated.
    unsafe { LoadLibraryW(w!("C:\\Windows\\System32\\onnxruntime.dll")) }
        .or_else(|_| unsafe { LoadLibraryW(w!("onnxruntime.dll")) })
        .map_err(|err| format!("Failed to load onnxruntime.dll: {err}"))
}

impl OrtRuntime {
    fn load() -> std::result::Result<Self, String> {
        let mut dll_guard = DllModuleGuard(load_ort_library()?);

        // SAFETY: `dll_guard.0` is a valid loaded `onnxruntime.dll` handle.
        let Some(proc_addr) =
            (unsafe { GetProcAddress(dll_guard.0, PCSTR(c"OrtGetApiBase".as_ptr().cast())) })
        else {
            return Err("Symbol OrtGetApiBase not found in onnxruntime.dll".to_string());
        };
        // SAFETY: `OrtGetApiBase` has `extern "system"` ABI returning `*const OrtApiBase`.
        let get_api_base = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, OrtGetApiBaseFn>(proc_addr)
        };

        // SAFETY: `get_api_base` takes no arguments and returns a static pointer to `OrtApiBase`.
        let base = unsafe { get_api_base() };
        if base.is_null() {
            return Err("OrtGetApiBase returned null".to_string());
        }

        // SAFETY: `base` points to a valid static `OrtApiBase`.
        let Some(get_api) = (unsafe { (*base).get_api }) else {
            return Err("OrtApiBase::GetApi is null".to_string());
        };

        // SAFETY: `get_api` returns the `OrtApi` vtable for `ORT_API_VERSION` or null if unsupported.
        let vtable = unsafe { get_api(ORT_API_VERSION) };
        if vtable.is_null() {
            return Err(format!(
                "OrtApiBase::GetApi({ORT_API_VERSION}) returned null"
            ));
        }

        // SAFETY: `vtable` is a valid `OrtApi` table compatible with `ORT_API_VERSION = 10`.
        let api = unsafe { OrtApiFns::from_vtable(vtable)? };

        let mut env_ptr: *mut c_void = ptr::null_mut();
        // SAFETY: `env_ptr` is a valid out-pointer and `logid` is a static NUL-terminated C string.
        let status = unsafe {
            (api.create_env)(
                ORT_LOGGING_LEVEL_ERROR,
                c"ZaloRustRMBG".as_ptr(),
                &mut env_ptr,
            )
        };
        let env = OrtEnvGuard::try_new(env_ptr, api.release_env);
        check_status(&api, status).map_err(|err| err.to_string())?;
        let env = env.ok_or_else(|| "OrtApi::CreateEnv returned null handle".to_string())?;

        Ok(Self {
            env,
            api,
            _vtable: vtable,
            _hmod: dll_guard.disarm(),
        })
    }
}

fn ort_runtime() -> Result<&'static OrtRuntime> {
    match ORT_RUNTIME.get_or_init(OrtRuntime::load) {
        Ok(rt) => Ok(rt),
        Err(err) => Err(anyhow!("{err}")),
    }
}

fn create_session(rt: &OrtRuntime, model_path: &Path) -> Result<OrtSessionGuard> {
    let mut opts_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `opts_ptr` is a valid out-pointer for `CreateSessionOptions`.
    let status = unsafe { (rt.api.create_session_options)(&mut opts_ptr) };
    let opts = OrtSessionOptionsGuard::try_new(opts_ptr, rt.api.release_session_options);
    check_status(&rt.api, status)?;
    let opts = opts.ok_or_else(|| anyhow!("CreateSessionOptions returned null handle"))?;

    // SAFETY: `opts.ptr` is a live `OrtSessionOptions*`.
    let status = unsafe { (rt.api.set_session_graph_opt_level)(opts.ptr, ORT_ENABLE_ALL) };
    check_status(&rt.api, status)?;

    // SAFETY: `opts.ptr` is a live `OrtSessionOptions*`.
    let status = unsafe { (rt.api.set_intra_op_num_threads)(opts.ptr, default_intra_op_threads()) };
    check_status(&rt.api, status)?;

    let mut wide_path: Vec<u16> = model_path.as_os_str().encode_wide().collect();
    if wide_path.contains(&0) {
        return Err(anyhow!("Đường dẫn mô hình chứa ký tự NUL không hợp lệ"));
    }
    wide_path.push(0);

    let mut session_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `rt.env.ptr`, `wide_path`, and `opts.ptr` remain valid for the duration of `CreateSession`.
    let status = unsafe {
        (rt.api.create_session)(
            rt.env.ptr.cast_const(),
            wide_path.as_ptr(),
            opts.ptr.cast_const(),
            &mut session_ptr,
        )
    };
    let session = OrtSessionGuard::try_new(session_ptr, rt.api.release_session);
    check_status(&rt.api, status)?;
    session.ok_or_else(|| anyhow!("CreateSession returned null handle"))
}

fn run_session_matte(
    rt: &OrtRuntime,
    session_ptr: *mut c_void,
    spec: &SegmentationModelSpec,
    input_nchw_f32: &[f32],
) -> Result<Vec<f32>> {
    let matte_len = (spec.width as usize)
        .checked_mul(spec.height as usize)
        .filter(|&n| n > 0)
        .ok_or_else(|| anyhow!("Kích thước mặt nạ AI không hợp lệ"))?;

    let mut mem_info_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `mem_info_ptr` is a valid out-pointer for `CreateCpuMemoryInfo`.
    let status = unsafe {
        (rt.api.create_cpu_memory_info)(ORT_ARENA_ALLOCATOR, ORT_MEM_TYPE_DEFAULT, &mut mem_info_ptr)
    };
    let mem_info = OrtMemoryInfoGuard::try_new(mem_info_ptr, rt.api.release_memory_info);
    check_status(&rt.api, status)?;
    let mem_info = mem_info.ok_or_else(|| anyhow!("CreateCpuMemoryInfo returned null handle"))?;

    let input_shape: [i64; 4] = [1, 3, i64::from(spec.height), i64::from(spec.width)];
    let input_bytes = std::mem::size_of_val(input_nchw_f32);
    let mut input_tensor_ptr: *mut c_void = ptr::null_mut();
    // SAFETY:
    // - `mem_info.ptr` is a live `OrtMemoryInfo*`.
    // - `input_nchw_f32` matches `input_bytes` and `input_shape`.
    // - ONNX Runtime only reads the input buffer; `InputTensorGuard` drops before the slice borrow ends.
    let status = unsafe {
        (rt.api.create_tensor_with_data_as_ort_value)(
            mem_info.ptr.cast_const(),
            input_nchw_f32.as_ptr().cast_mut().cast::<c_void>(),
            input_bytes,
            input_shape.as_ptr(),
            input_shape.len(),
            ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
            &mut input_tensor_ptr,
        )
    };
    let input_guard_raw = OrtValueGuard::try_new(input_tensor_ptr, rt.api.release_value);
    check_status(&rt.api, status)?;
    let input_tensor = InputTensorGuard {
        value: input_guard_raw
            .ok_or_else(|| anyhow!("CreateTensorWithDataAsOrtValue returned null handle"))?,
        _data: PhantomData,
    };

    let input_names: [*const c_char; 1] = [spec.input_name.as_ptr()];
    let output_names: [*const c_char; 1] = [spec.output_name.as_ptr()];
    let inputs: [*const c_void; 1] = [input_tensor.value.ptr.cast_const()];
    let mut output_ptr: *mut c_void = ptr::null_mut();

    // SAFETY:
    // - `session_ptr` is a live `OrtSession*` guarded by `SESSION_CACHE`.
    // - `input_names`, `inputs`, and `output_names` have length 1 with valid C strings and tensor value.
    // - `input_tensor` keeps `input_nchw_f32` valid for the full `Run` call.
    let status = unsafe {
        (rt.api.run)(
            session_ptr,
            ptr::null(),
            input_names.as_ptr(),
            inputs.as_ptr(),
            inputs.len(),
            output_names.as_ptr(),
            output_names.len(),
            &mut output_ptr,
        )
    };
    let output_tensor = OrtValueGuard::try_new(output_ptr, rt.api.release_value);
    drop(input_tensor);
    check_status(&rt.api, status)?;
    let output_tensor =
        output_tensor.ok_or_else(|| anyhow!("ONNX Runtime Run returned null output tensor"))?;

    let mut shape_info_ptr: *mut c_void = ptr::null_mut();
    // SAFETY: `output_tensor.ptr` is a live `OrtValue*`.
    let status = unsafe {
        (rt.api.get_tensor_type_and_shape)(output_tensor.ptr.cast_const(), &mut shape_info_ptr)
    };
    let shape_info =
        OrtShapeInfoGuard::try_new(shape_info_ptr, rt.api.release_tensor_type_and_shape_info);
    check_status(&rt.api, status)?;
    let shape_info =
        shape_info.ok_or_else(|| anyhow!("GetTensorTypeAndShape returned null handle"))?;

    let mut elem_count: usize = 0;
    // SAFETY: `shape_info.ptr` is a live `OrtTensorTypeAndShapeInfo*`.
    let status = unsafe {
        (rt.api.get_tensor_shape_element_count)(shape_info.ptr.cast_const(), &mut elem_count)
    };
    check_status(&rt.api, status)?;
    if elem_count != matte_len {
        return Err(anyhow!(
            "Kích thước tensor đầu ra AI không khớp: nhận {elem_count} phần tử, cần {matte_len}"
        ));
    }

    let mut out_data: *mut c_void = ptr::null_mut();
    // SAFETY: `output_tensor.ptr` is a live tensor with `matte_len` elements.
    let status = unsafe { (rt.api.get_tensor_mutable_data)(output_tensor.ptr, &mut out_data) };
    check_status(&rt.api, status)?;
    if out_data.is_null() {
        return Err(anyhow!("GetTensorMutableData returned null pointer"));
    }

    let out_f32_ptr = out_data.cast::<f32>();
    let matte = if !out_f32_ptr.is_aligned() {
        let mut buf = vec![0.0_f32; matte_len];
        // SAFETY: `out_data` points to `matte_len` floats owned by `output_tensor`.
        unsafe {
            ptr::copy_nonoverlapping(
                out_data.cast::<u8>(),
                buf.as_mut_ptr().cast::<u8>(),
                matte_len * std::mem::size_of::<f32>(),
            );
        }
        buf
    } else {
        // SAFETY: `out_f32_ptr` is non-null, aligned for `f32`, and valid for `matte_len` floats while `output_tensor` is alive.
        unsafe { std::slice::from_raw_parts(out_f32_ptr.cast_const(), matte_len).to_vec() }
    };

    if matte.iter().any(|v| !v.is_finite()) {
        return Err(anyhow!(
            "Mặt nạ AI chứa giá trị không hợp lệ (NaN/Inf)"
        ));
    }

    Ok(matte)
}

/// Returns `true` if Windows `onnxruntime.dll` loaded and initialized cleanly.
pub fn is_onnxruntime_available() -> bool {
    ort_runtime().is_ok()
}

/// Runs `[1, 3, H, W]` NCHW `f32` segmentation inference and returns the `H * W` output tensor.
pub fn run_segmentation_matte(
    model_path: &Path,
    spec: &SegmentationModelSpec,
    input_nchw_f32: &[f32],
) -> Result<Vec<f32>> {
    if spec.width == 0 || spec.height == 0 {
        return Err(anyhow!("Kích thước mô hình tách nền AI không hợp lệ"));
    }
    let expected_input_len = (spec.width as usize)
        .checked_mul(spec.height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| anyhow!("Kích thước tensor đầu vào AI bị tràn"))?;
    if input_nchw_f32.len() != expected_input_len {
        return Err(anyhow!(
            "Kích thước tensor đầu vào AI không hợp lệ: nhận {} phần tử, cần {} (1x3x{}x{})",
            input_nchw_f32.len(),
            expected_input_len,
            spec.height,
            spec.width
        ));
    }
    if !model_path.is_file() {
        return Err(anyhow!(
            "Không tìm thấy tệp mô hình ONNX tách nền: {}",
            model_path.display()
        ));
    }

    let rt = ort_runtime()?;
    let mut cache = SESSION_CACHE
        .lock()
        .map_err(|_| anyhow!("ONNX Runtime session cache mutex poisoned"))?;

    let need_new_session = match cache.as_ref() {
        Some(entry) => entry.model_path != model_path,
        None => true,
    };
    if need_new_session {
        *cache = None;
        let session = create_session(rt, model_path)?;
        *cache = Some(CachedOrtSession {
            model_path: model_path.to_path_buf(),
            session,
        });
    }

    let session_ptr = cache
        .as_ref()
        .map(|entry| entry.session.ptr)
        .ok_or_else(|| anyhow!("Không thể khởi tạo phiên ONNX Runtime"))?;

    run_session_matte(rt, session_ptr, spec, input_nchw_f32)
}

/// Releases any cached ONNX Runtime inference session.
pub fn release_cached_session() {
    match SESSION_CACHE.lock() {
        Ok(mut cache) => {
            *cache = None;
        }
        Err(poisoned) => {
            *poisoned.into_inner() = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SPEC: SegmentationModelSpec = SegmentationModelSpec {
        input_name: c"input_image",
        output_name: c"output_image",
        width: 512,
        height: 512,
    };

    #[test]
    fn runtime_availability_and_release_do_not_panic() {
        let _available = is_onnxruntime_available();
        assert!((2..=8).contains(&default_intra_op_threads()));
        release_cached_session();
        release_cached_session();
    }

    #[test]
    fn run_segmentation_rejects_wrong_input_length_and_zero_dim() {
        let err = run_segmentation_matte(Path::new("unused_model.onnx"), &TEST_SPEC, &[0.0_f32; 16])
            .expect_err("wrong input tensor length must return Err");
        assert!(err.to_string().contains("512"));

        let zero_spec = SegmentationModelSpec {
            width: 0,
            ..TEST_SPEC
        };
        assert!(run_segmentation_matte(Path::new("unused_model.onnx"), &zero_spec, &[]).is_err());
    }

    #[test]
    fn run_segmentation_rejects_missing_model_path() {
        let missing = std::env::temp_dir().join(format!(
            "zalorust_missing_seg_model_{}.onnx",
            std::process::id()
        ));
        assert!(!missing.exists());
        let input = vec![0.0_f32; 3 * 512 * 512];
        let err = run_segmentation_matte(&missing, &TEST_SPEC, &input)
            .expect_err("missing ONNX model path must return Err");
        assert!(!err.to_string().is_empty());
        release_cached_session();
    }
}
