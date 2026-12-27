//! 程序入口：解析命令行参数并交给 `cli::run` 分发。

use std::process::ExitCode;

fn main() -> ExitCode {
    vitalguard_rs::cli::run()
}
