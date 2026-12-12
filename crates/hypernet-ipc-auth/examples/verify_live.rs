//! 实机验证：以当前用户身份连接 Core 管道并校验服务端身份。
//! 用法：cargo run -p hypernet-ipc-auth --example verify_live
use std::fs::OpenOptions;

fn main() {
    let path = r"\\.\pipe\hypernet-core";
    match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => match hypernet_ipc_auth::verify_pipe_server_file(&file) {
            Ok(id) => println!("OK pid={} image={}", id.pid, id.image_path),
            Err(e) => {
                eprintln!("AUTH FAIL: {e:#}");
                std::process::exit(1);
            }
        },
        Err(e) => {
            eprintln!("OPEN FAIL: {e}");
            std::process::exit(2);
        }
    }
}
