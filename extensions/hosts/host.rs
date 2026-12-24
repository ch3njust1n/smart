#![forbid(unsafe_code)]
use serde_json::{from_str, json};
use smart_vm::{InvokeContext, SmartRuntime};
use std::io::{self, BufRead};
fn main() {
    let mut lines = io::stdin().lock().lines().map(Result::unwrap);
    let rt = SmartRuntime::new(&lines.next().unwrap()).unwrap();
    for line in lines {
        let t: Vec<_> = line.split('\t').collect();
        let reply = match t[0] {
            "R" => rt
                .register_envelope(from_str(t[1]).unwrap())
                .map(|_| json!({"ok":true})),
            "S" => rt
                .stage_patch(from_str(t[1]).unwrap())
                .map(|_| json!({"ok":true})),
            "A" => rt
                .activate_patch(from_str(t[1]).unwrap())
                .map(|_| json!({"ok":true})),
            "I" => rt
                .invoke(t[1], &from_str(t[2]).unwrap(), &InvokeContext::default())
                .map(|r| json!({"ok":true,"result":r})),
            _ => panic!("unknown operation"),
        };
        println!(
            "{}",
            reply.unwrap_or_else(|err| json!({"ok":false,"error":err}))
        );
    }
}
