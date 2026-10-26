//! 激活状态密封的**跨实现对拍**入口。
//!
//! 用法:
//!   cargo run --example activation_seal -- seal   <machine_hash> <state_json_file>
//!   cargo run --example activation_seal -- unseal <envelope_file>
//!
//! `seal` 打到标准输出的是**信封 JSON**(和 Electron 版 `main.js` 的
//! `sealActivationState` 逐字节相同);`unseal` 把信封文件解成状态 JSON。
//!
//! 配套脚本:`tauri-app/verify-activation-seal.sh`
//! (它拿这个入口和 Electron 的算法对拍,两边互读)。

use simuinput_tauri::commands::activation;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 3 {
        eprintln!("用法: activation_seal seal <machine_hash> <state_json_file>");
        eprintln!("      activation_seal unseal <envelope_file>");
        std::process::exit(2);
    }
    match args[1].as_str() {
        "seal" => {
            if args.len() < 4 {
                eprintln!("用法: activation_seal seal <machine_hash> <state_json_file>");
                std::process::exit(2);
            }
            let machine_hash = &args[2];
            let state = std::fs::read_to_string(&args[3]).unwrap_or_else(|e| {
                eprintln!("读不到状态文件: {}", e);
                std::process::exit(2);
            });
            // 状态文件末尾的换行不算内容 —— 去掉再封,否则 mac 会和别处对不上。
            println!("{}", activation::seal(state.trim_end(), machine_hash));
        }
        "unseal" => {
            let envelope = std::fs::read_to_string(&args[2]).unwrap_or_else(|e| {
                eprintln!("读不到信封文件: {}", e);
                std::process::exit(2);
            });
            match activation::unseal(envelope.trim()) {
                Some(state) => println!("{}", state),
                None => {
                    eprintln!("解不开: 信封被改过 / 版本不对 / 机器对不上");
                    std::process::exit(1);
                }
            }
        }
        other => {
            eprintln!("未知子命令: {}", other);
            std::process::exit(2);
        }
    }
}
