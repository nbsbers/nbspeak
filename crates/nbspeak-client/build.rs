//! 编译 C 垫片为独立 /MD DLL，并把 GigaEdge 运行资源复制到可执行文件旁
//! （`<target>/<profile>/` 与 `deps/`）。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let target = env::var("TARGET").expect("TARGET");
    if target != "x86_64-pc-windows-msvc" {
        panic!("nbspeak-client 仅支持 x86_64-pc-windows-msvc，当前目标：{target}");
    }

    // OUT_DIR = <target>/<profile>/build/<pkg>-<hash>/out
    let profile_dir = out_dir
        .ancestors()
        .nth(3)
        .expect("OUT_DIR 结构不符合预期")
        .to_path_buf();
    let deps_dir = profile_dir.join("deps");

    let shim_src = manifest_dir.join("native").join("gigaedge_shim.c");
    let resources = manifest_dir.join("resources").join("gigaedge");
    println!("cargo:rerun-if-changed={}", shim_src.display());
    println!("cargo:rerun-if-changed={}", resources.display());

    let include = resources.join("include");
    let import_lib = resources.join("lib").join("giga-edge-enhance.lib");
    assert!(shim_src.exists(), "缺少垫片源码：{}", shim_src.display());
    assert!(import_lib.exists(), "缺少导入库：{}", import_lib.display());

    let obj = out_dir.join("gigaedge_shim.obj");
    let shim_dll = out_dir.join("gigaedge_shim.dll");

    // /MD：与 giga-edge-enhance.dll 共享 UCRT 堆。写临时 bat 规避 cmd 引号转义问题。
    let vcvars = locate_vcvars64();
    let bat = out_dir.join("build_gigaedge_shim.bat");
    let script = format!(
        "@echo off\r\ncall \"{vcvars}\" >nul\r\ncl /nologo /c /O2 /MD /W3 /D_CRT_SECURE_NO_WARNINGS /I\"{include}\" /Fo\"{obj}\" \"{src}\" || exit /b 1\r\nlink /nologo /DLL \"{obj}\" \"{lib}\" /OUT:\"{dll}\" || exit /b 1\r\n",
        vcvars = vcvars.display(),
        include = include.display(),
        obj = obj.display(),
        src = shim_src.display(),
        lib = import_lib.display(),
        dll = shim_dll.display(),
    );
    std::fs::write(&bat, script).expect("写入垫片构建脚本失败");
    let output = Command::new("cmd")
        .args(["/C", bat.to_string_lossy().as_ref()])
        .current_dir(&out_dir)
        .output()
        .expect("无法启动 cmd 编译垫片");
    if !output.status.success() {
        panic!(
            "垫片编译/链接失败（exit {:?}）\n--- stdout ---\n{}\n--- stderr ---\n{}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    let runtime_dlls = [
        "giga-edge-enhance.dll",
        "onnxruntime.dll",
        "onnxruntime_providers_shared.dll",
        "fmt.dll",
    ];
    for dir in [profile_dir, deps_dir] {
        fs::create_dir_all(&dir).expect("创建目标目录失败");
        copy_file(&shim_dll, &dir.join("gigaedge_shim.dll"));
        for name in runtime_dlls {
            copy_file(&resources.join("bin").join(name), &dir.join(name));
        }
        copy_dir_recursive(&resources.join("models"), &dir.join("models"));
    }
}

fn locate_vcvars64() -> PathBuf {
    let vswhere = Path::new(r"C:\Program Files (x86)\Microsoft Visual Studio\Installer\vswhere.exe");
    let installation = if vswhere.exists() {
        let out = Command::new(vswhere)
            .args([
                "-latest",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-property",
                "installationPath",
            ])
            .output()
            .expect("无法运行 vswhere");
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(PathBuf::from)
    } else {
        None
    };
    let installation = installation.unwrap_or_else(|| {
        panic!(
            "未找到 Visual Studio（需要含 C++ x64 生成工具的 Build Tools）；\
             请按 README.md 安装前置条件"
        )
    });
    let vcvars = installation
        .join("VC")
        .join("Auxiliary")
        .join("Build")
        .join("vcvars64.bat");
    assert!(vcvars.exists(), "缺少 vcvars64.bat：{}", vcvars.display());
    vcvars
}

fn copy_file(src: &Path, dst: &Path) {
    fs::copy(src, dst).unwrap_or_else(|e| panic!("复制 {} → {} 失败：{e}", src.display(), dst.display()));
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("创建目录失败");
    for entry in fs::read_dir(src).expect("读取目录失败") {
        let entry = entry.expect("读取目录项失败");
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            copy_dir_recursive(&path, &target);
        } else {
            copy_file(&path, &target);
        }
    }
}
