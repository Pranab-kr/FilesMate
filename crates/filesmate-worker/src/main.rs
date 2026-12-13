use std::env;
use std::process::ExitCode;

use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
struct WorkerHealthStub {
    status: &'static str,
    version: &'static str,
    protocol_version: u32,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();

    if args.iter().any(|arg| arg == "--version" || arg == "-V") {
        println!("filesmate-worker {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    if args.iter().any(|arg| arg == "--health") {
        let payload = WorkerHealthStub {
            status: "ok",
            version: env!("CARGO_PKG_VERSION"),
            protocol_version: 1,
        };
        match serde_json::to_string(&payload) {
            Ok(json) => {
                println!("{json}");
                return ExitCode::SUCCESS;
            }
            Err(err) => {
                eprintln!("failed to serialize health stub: {err}");
                return ExitCode::FAILURE;
            }
        }
    }

    println!(
        "filesmate-worker {} (phase-1 stub)",
        env!("CARGO_PKG_VERSION")
    );
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_stub_serializes_snake_case() {
        let stub = WorkerHealthStub {
            status: "ok",
            version: env!("CARGO_PKG_VERSION"),
            protocol_version: 1,
        };
        let value = serde_json::to_value(&stub).expect("serialize health stub");
        assert_eq!(value["status"], "ok");
        assert_eq!(value["protocol_version"], 1);
    }
}
