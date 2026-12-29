use std::{env, path::PathBuf, process::Command};

fn run(command: &mut Command) {
    let status = command.status().expect("could not start native build tool");
    assert!(status.success(), "ROS parser bridge build failed");
}

fn main() {
    for path in [
        "native/CMakeLists.txt",
        "native/parser.c",
        "native/effective.cpp",
        "native/read_item.h",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    for name in ["AMENT_PREFIX_PATH", "CMAKE_PREFIX_PATH", "CC", "CXX", "AR"] {
        println!("cargo:rerun-if-env-changed={name}");
    }

    let prefixes = env::var_os("AMENT_PREFIX_PATH").expect("source the ROS environment");
    let out = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let build = out.join("native-build");
    let profile = if matches!(env::var("PROFILE").as_deref(), Ok("release")) {
        "Release"
    } else {
        "Debug"
    };
    run(Command::new("cmake")
        .args(["-S", "native", "-B"])
        .arg(&build)
        .arg(format!("-DCMAKE_BUILD_TYPE={profile}"))
        .arg(format!(
            "-DCMAKE_ARCHIVE_OUTPUT_DIRECTORY={}",
            out.display()
        )));
    run(Command::new("cmake").arg("--build").arg(&build));

    println!("cargo:rustc-link-search=native={}", out.display());
    for package in ["rcl_yaml_param_parser", "rcutils", "rclcpp"] {
        let prefix = env::split_paths(&prefixes)
            .find(|p| p.join(format!("lib/lib{package}.so")).is_file())
            .unwrap_or_else(|| panic!("ROS library {package} not found"));
        println!(
            "cargo:rustc-link-search=native={}",
            prefix.join("lib").display()
        );
    }
    println!("cargo:rustc-link-lib=static=anbai_parser_bridge");
    println!("cargo:rustc-link-lib=dylib=rcl_yaml_param_parser");
    println!("cargo:rustc-link-lib=dylib=rcutils");
    println!("cargo:rustc-link-lib=dylib=rclcpp");
    println!("cargo:rustc-link-lib=dylib=stdc++");
}
