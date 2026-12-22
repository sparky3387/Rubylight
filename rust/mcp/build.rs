//! Embed Windows version resources for `rubylight-mcp.exe` so packaged
//! Windows installers and SignPath/Certum signing validate product metadata.
include!("../assets/version_info.rs");

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=../assets/version_info.rs");
    let rc = write_resource(
        "rubylight-mcp",
        Some("rubylight-mcp.exe"),
        "",
        "Rubylight MCP server",
        false,
    );
    embed_resource::compile_for(&rc, ["rubylight-mcp"], embed_resource::NONE)
        .manifest_optional()
        .unwrap();
}
