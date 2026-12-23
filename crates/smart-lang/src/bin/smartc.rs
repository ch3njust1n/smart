use smart_ir::verify_program_against_envelope;
use smart_lang::{emit_smt2, parse_envelope, parse_program};
use std::env;
use std::fs;
use std::process;

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        eprintln!("Usage:\n  smartc compile-envelope <envelope.smart>\n  smartc compile-patch <envelope.smart> <patch.smart>");
        process::exit(2);
    }

    match args[1].as_str() {
        "compile-envelope" => {
            let src = fs::read_to_string(&args[2]).unwrap_or_else(|e| {
                eprintln!("Read error: {e}");
                process::exit(1);
            });
            match parse_envelope(&src) {
                Ok(env) => {
                    let spec_hash = env.spec_hash();
                    let out = serde_json::json!({
                        "ok": true,
                        "spec_hash": spec_hash,
                        "envelope": env,
                    });
                    println!("{}", serde_json::to_string(&out).unwrap());
                }
                Err(err) => {
                    let out = serde_json::json!({ "ok": false, "error": err });
                    println!("{}", serde_json::to_string(&out).unwrap());
                    process::exit(1);
                }
            }
        }
        "compile-patch" => {
            if args.len() < 4 {
                eprintln!("Usage: smartc compile-patch <envelope.smart> <patch.smart>");
                process::exit(2);
            }
            let env_src = fs::read_to_string(&args[2]).unwrap_or_else(|e| {
                eprintln!("Read envelope error: {e}");
                process::exit(1);
            });
            let patch_src = fs::read_to_string(&args[3]).unwrap_or_else(|e| {
                eprintln!("Read patch error: {e}");
                process::exit(1);
            });
            let env = match parse_envelope(&env_src) {
                Ok(e) => e,
                Err(err) => {
                    println!("{}", serde_json::json!({"ok": false, "stage": "parse_envelope", "error": err}));
                    process::exit(1);
                }
            };
            let prog = match parse_program(&patch_src) {
                Ok(p) => p,
                Err(err) => {
                    println!("{}", serde_json::json!({"ok": false, "stage": "parse_patch", "error": err}));
                    process::exit(1);
                }
            };
            if let Err(verr) = verify_program_against_envelope(&env, &prog) {
                println!("{}", serde_json::json!({
                    "ok": false,
                    "stage": "static_verify",
                    "error_code": verr.code,
                    "error": verr.message
                }));
                process::exit(1);
            }
            let smt2 = emit_smt2(&env, &prog).unwrap_or_else(|err| {
                println!("{}", serde_json::json!({"ok": false, "stage": "smt_lowering", "error": err}));
                process::exit(1);
            });
            let out = serde_json::json!({
                "ok": true,
                "spec_hash": env.spec_hash(),
                "payload_sha256": prog.sha256_hex(),
                "program": prog,
                "smt2": smt2,
            });
            println!("{}", serde_json::to_string(&out).unwrap());
        }
        other => {
            eprintln!("Unknown subcommand `{other}`");
            process::exit(2);
        }
    }
}
