//! GigaEdge Enhance 安全包装：运行时加载 `gigaedge_shim.dll`，失败返回错误
//! 供调用方降级为原始麦克风直通。所有调用必须在同一采集处理线程。

use std::ffi::{c_char, c_void, CString};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// 临时配置文件名序号（避免并发初始化时同名临时文件互相删除）。
static TEMP_CONFIG_SEQ: AtomicU64 = AtomicU64::new(0);

/// 垫片错误码（与 native/gigaedge_shim.c 保持一致）。
const GEE_SHIM_OK: i32 = 0;
const GEE_SHIM_ERR_BAD_ARGS: i32 = -1;
const GEE_SHIM_ERR_ALLOC: i32 = -2;
const GEE_SHIM_ERR_INIT: i32 = -3;
const GEE_SHIM_ERR_PROCESS: i32 = -4;
const GEE_SHIM_ERR_OVERFLOW: i32 = -5;

/// 包装层错误；错误信息可读且不暴露指针细节。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GigaEdgeError {
    /// 垫片 DLL 或其依赖未找到/加载失败。
    LibraryLoad,
    /// 垫片导出函数缺失。
    MissingSymbol,
    /// 参数非法（编程错误）。
    BadArgs,
    /// 模型初始化失败（配置缺失、模型损坏等）。
    Init,
    /// 处理调用失败。
    Process,
    /// 调用方输出缓冲不足（编程错误）。
    Overflow,
}

/// 不透明垫片句柄（定义见 native/gigaedge_shim.c）。
#[repr(C)]
pub struct ShimHandle {
    _private: [u8; 0],
}

type ShimCreateFn = unsafe extern "C" fn(
    backend_dir: *const c_char,
    config_path: *const c_char,
    sample_rate: u32,
    out: *mut *mut ShimHandle,
) -> i32;
type ShimProcessFn = unsafe extern "C" fn(
    handle: *mut ShimHandle,
    input: *const f32,
    input_samples: u64,
    output: *mut f32,
    output_capacity_samples: u64,
    output_samples: *mut u64,
) -> i32;
type ShimDestroyFn = unsafe extern "C" fn(handle: *mut *mut ShimHandle);

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(name: *const u16) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
    fn FreeLibrary(module: *mut c_void) -> i32;
}

/// 已解析的垫片导出函数集合。
struct ShimApi {
    _module: *mut c_void,
    create: ShimCreateFn,
    process: ShimProcessFn,
    destroy: ShimDestroyFn,
}

impl ShimApi {
    /// 加载 `gigaedge_shim.dll`（可执行文件目录优先）并解析三个导出函数。
    fn load() -> Result<ShimApi, GigaEdgeError> {
        let name: Vec<u16> = std::ffi::OsStr::new("gigaedge_shim.dll")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let module = unsafe { LoadLibraryW(name.as_ptr()) };
        if module.is_null() {
            return Err(GigaEdgeError::LibraryLoad);
        }
        unsafe {
            let create = get_symbol::<ShimCreateFn>(module, b"gigaedge_shim_create\0")?;
            let process = get_symbol::<ShimProcessFn>(module, b"gigaedge_shim_process\0")?;
            let destroy = get_symbol::<ShimDestroyFn>(module, b"gigaedge_shim_destroy\0")?;
            Ok(ShimApi {
                _module: module,
                create,
                process,
                destroy,
            })
        }
    }
}

unsafe fn get_symbol<T: Copy>(module: *mut c_void, name: &[u8]) -> Result<T, GigaEdgeError> {
    unsafe {
        let addr = GetProcAddress(module, name.as_ptr());
        if addr.is_null() {
            return Err(GigaEdgeError::MissingSymbol);
        }
        Ok(std::mem::transmute_copy::<*mut c_void, T>(&addr))
    }
}

impl Drop for ShimApi {
    fn drop(&mut self) {
        if !self._module.is_null() {
            unsafe { FreeLibrary(self._module) };
        }
    }
}

/// GigaEdge 降噪上下文。创建、process、销毁都必须在同一线程执行；
/// 因此不实现 `Sync`，由采集处理线程独占持有。
pub struct GigaEdge {
    api: Box<ShimApi>,
    handle: *mut ShimHandle,
    sample_rate: u32,
}

// 垫片句柄只在拥有它的线程上被调用（麦克风处理线程），跨线程移动所有权是安全的。
unsafe impl Send for GigaEdge {}

impl GigaEdge {
    /// 以指定 config.yaml 与采样率初始化。
    ///
    /// SDK v1.0.0 把 `model_path` 相对值按进程 CWD 解析，因此读取原配置后把
    /// `model_path` 改写为绝对路径写入临时配置再传给 SDK。
    pub fn open(config_path: &Path, sample_rate: u32) -> Result<GigaEdge, GigaEdgeError> {
        let config_path = abs_forward(config_path).ok_or(GigaEdgeError::BadArgs)?;
        let dir = match config_path.rsplit_once('/') {
            Some((dir, _)) => dir,
            None => return Err(GigaEdgeError::BadArgs),
        };
        let original = std::fs::read_to_string(&config_path)
            .map_err(|_| GigaEdgeError::Init)?;
        let model_file = original
            .lines()
            .map(str::trim_start)
            .find_map(|line| line.strip_prefix("model_path:"))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or(GigaEdgeError::Init)?;
        let model_path = if Path::new(model_file).is_absolute() {
            model_file.replace('\\', "/")
        } else {
            format!("{dir}/{model_file}")
        };
        let adjusted = with_absolute_model_path(&original, &model_path)
            .ok_or(GigaEdgeError::Init)?;

        let backend_dir = Self::backend_dir().ok_or(GigaEdgeError::Init)?;
        let backend_c = CString::new(backend_dir.to_string_lossy().as_ref())
            .map_err(|_| GigaEdgeError::BadArgs)?;

        // 临时配置（每次初始化使用唯一文件名，避免并发测试或重入时互相覆盖/删除）
        let seq = TEMP_CONFIG_SEQ.fetch_add(1, Ordering::Relaxed);
        let temp_config = std::env::temp_dir().join(format!(
            "nbspeak-gigaedge-{}-{}.yaml",
            std::process::id(),
            seq
        ));
        std::fs::write(&temp_config, adjusted).map_err(|_| GigaEdgeError::Init)?;

        let path_c = CString::new(temp_config.to_string_lossy().as_ref())
            .map_err(|_| GigaEdgeError::BadArgs)?;
        let api = Box::new(ShimApi::load()?);
        let mut handle: *mut ShimHandle = std::ptr::null_mut();
        let rc = unsafe {
            (api.create)(
                backend_c.as_ptr(),
                path_c.as_ptr(),
                sample_rate,
                &mut handle,
            )
        };
        let _ = std::fs::remove_file(&temp_config); // SDK 只在 Init 时读配置
        if rc != GEE_SHIM_OK || handle.is_null() {
            return Err(map_create_error(rc));
        }
        Ok(GigaEdge {
            api,
            handle,
            sample_rate,
        })
    }

    /// 从可执行文件所在目录解析 `models/quality48/onnx/config.yaml`。
    pub fn default_config_path() -> Option<PathBuf> {
        Some(
            std::env::current_exe()
                .ok()?
                .parent()?
                .join("models")
                .join("quality48")
                .join("onnx")
                .join("config.yaml"),
        )
    }

    /// ONNX 后端 SDK 目录（`gigaedge/onnx`）。
    pub fn backend_dir() -> Option<PathBuf> {
        Some(
            std::env::current_exe()
                .ok()?
                .parent()?
                .join("gigaedge")
                .join("onnx"),
        )
    }

    /// 链接冒烟：仅加载垫片 DLL（不初始化模型、不开上下文）。
    pub fn shim_available() -> bool {
        matches!(ShimApi::load(), Ok(_))
    }

    /// 以固定的 quality48 ONNX 模型初始化。
    pub fn open_default(sample_rate: u32) -> Result<GigaEdge, GigaEdgeError> {
        let path = Self::default_config_path().ok_or(GigaEdgeError::BadArgs)?;
        GigaEdge::open(&path, sample_rate)
    }

    /// 处理一段输入采样，把输出写入 `output`，返回输出采样数（0 = 模型累积中）。
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) -> Result<usize, GigaEdgeError> {
        let mut produced: u64 = 0;
        let rc = unsafe {
            (self.api.process)(
                self.handle,
                input.as_ptr(),
                input.len() as u64,
                output.as_mut_ptr(),
                output.len() as u64,
                &mut produced,
            )
        };
        match rc {
            GEE_SHIM_OK => Ok(produced as usize),
            GEE_SHIM_ERR_OVERFLOW => Err(GigaEdgeError::Overflow),
            GEE_SHIM_ERR_PROCESS => Err(GigaEdgeError::Process),
            GEE_SHIM_ERR_BAD_ARGS => Err(GigaEdgeError::BadArgs),
            _ => Err(GigaEdgeError::Process),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
}

impl Drop for GigaEdge {
    fn drop(&mut self) {
        // 先销毁上下文与 denoiser（垫片内），再释放 DLL（ShimApi::drop）。
        unsafe {
            let mut handle = std::ptr::replace(&mut self.handle, std::ptr::null_mut());
            (self.api.destroy)(&mut handle);
        }
    }
}

fn map_create_error(rc: i32) -> GigaEdgeError {
    match rc {
        GEE_SHIM_ERR_BAD_ARGS => GigaEdgeError::BadArgs,
        GEE_SHIM_ERR_INIT => GigaEdgeError::Init,
        GEE_SHIM_ERR_ALLOC => GigaEdgeError::Init,
        _ => GigaEdgeError::Init,
    }
}

/// 把路径规整为绝对路径并使用 `/` 分隔。
fn abs_forward(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    if Path::new(text).is_absolute() {
        Some(text.replace('\\', "/"))
    } else {
        let cwd = std::env::current_dir().ok()?;
        Some(cwd.join(text).to_string_lossy().replace('\\', "/"))
    }
}

/// 把配置文本中的 `model_path:` 值替换为绝对路径。
fn with_absolute_model_path(config_text: &str, absolute_model_path: &str) -> Option<String> {
    let mut found = false;
    let mut out = String::with_capacity(config_text.len() + absolute_model_path.len());
    for line in config_text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("model_path:") {
            let indent = &line[..line.len() - trimmed.len()];
            out.push_str(&format!("{indent}model_path: {absolute_model_path}\r\n"));
            found = true;
        } else {
            out.push_str(line);
            out.push('\n');
        }
    }
    if found {
        Some(out)
    } else {
        None
    }
}
