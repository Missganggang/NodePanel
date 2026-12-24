fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto");
    // protox is a pure-Rust protobuf compiler, so building needs no `protoc` install.
    let files = protox::compile(
        [
            "core/configpb/config.proto",
            "app/proxyman/command/command.proto",
            "app/stats/command/command.proto",
            "app/router/command/command.proto",
            "proxy/vless/account.proto",
            "proxy/hysteria/account/config.proto",
        ],
        ["proto"],
    )?;
    tonic_prost_build::configure()
        .build_server(false)
        .include_file("xray_api.rs")
        .compile_fds(files)?;

    // The web interface is built separately (`pnpm build` in web/). Without it the panel still
    // compiles and says so when opened.
    std::fs::create_dir_all("web/dist")?;
    println!("cargo:rerun-if-changed=web/dist");
    Ok(())
}
