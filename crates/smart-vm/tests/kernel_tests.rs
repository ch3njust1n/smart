use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use smart_ir::{
    verify_program_against_envelope, Attestation, ContractEnvelope, IrProgram, IsolationTier,
    PatchBundle, PatchKind,
};
use smart_lang::{emit_smt2, parse_envelope, parse_program};
use smart_vm::{ActivateSpec, InMemoryCapProvider, InvokeContext, KernelEvent, RolloutMode, SmartRuntime};
use std::collections::HashMap;
use std::sync::Arc;
use std::thread;

fn sign_bundle(
    sk: &SigningKey,
    env: &ContractEnvelope,
    prog: IrProgram,
    parent_version: u64,
) -> PatchBundle {
    let payload_sha = prog.sha256_hex();
    let mut bundle = PatchBundle {
        bundle_version: 1,
        cell_id: env.cell_id.clone(),
        target_version: prog.version,
        parent_version,
        spec_hash: env.spec_hash(),
        kind: prog.kind,
        target_kind: "smart-ir-v1".into(),
        isolation_tier: IsolationTier::Tier0,
        payload_sha256: payload_sha,
        payload: prog,
        attestation: Attestation {
            verifier_id: "test-verifier".into(),
            static_verified: true,
            taint_verified: true,
            smt_proved: true,
            smt_obligations: vec!["out.discount >= 0 && out.discount <= in.subtotal".into()],
            unit_tests_passed: 10,
            property_fuzz_cases: 100,
            genuine_replay_pass_rate_bps: 10000,
            adversarial_probes_contained: 50,
            issued_at_ms: 1797895000000,
        },
        key_id: String::new(),
        signature_hex: String::new(),
    };
    let sig = sk.sign(&bundle.signing_bytes());
    bundle.signature_hex = hex::encode(sig.to_bytes());
    bundle
}

fn load_poc_file(name: &str) -> String {
    std::fs::read_to_string(format!("../../examples/minimal/{name}")).unwrap()
}

#[test]
fn test_taint_rejection_and_smt_emission() {
    let env = parse_envelope(&load_poc_file("envelope.smart")).unwrap();
    let v1 = parse_program(&load_poc_file("impl_v1.smart")).unwrap();
    let v2 = parse_program(&load_poc_file("impl_v2.smart")).unwrap();
    let bad_taint = parse_program(&load_poc_file("impl_bad_taint.smart")).unwrap();
    let bad_spec = parse_program(&load_poc_file("impl_bad_spec.smart")).unwrap();
    let guard = parse_program(&load_poc_file("guard_v1.smart")).unwrap();

    assert!(verify_program_against_envelope(&env, &v1).is_ok());
    assert!(verify_program_against_envelope(&env, &v2).is_ok());
    assert!(verify_program_against_envelope(&env, &guard).is_ok());

    let taint_err = verify_program_against_envelope(&env, &bad_taint).unwrap_err();
    assert_eq!(taint_err.code, "TAINTED_CAPABILITY_ARG");

    let smt_v1 = emit_smt2(&env, &v1).unwrap().unwrap();
    assert!(smt_v1.contains("(check-sat)"));
    let smt_bad = emit_smt2(&env, &bad_spec).unwrap().unwrap();
    assert!(smt_bad.contains("(+ in_subtotal 500)"));
}

#[test]
fn test_signature_tamper_hotswap_shadow_guard_and_rollback() {
    let sk = SigningKey::from_bytes(&[42u8; 32]);
    let pk_hex = hex::encode(sk.verifying_key().to_bytes());

    let env = parse_envelope(&load_poc_file("envelope.smart")).unwrap();
    let rt = Arc::new(SmartRuntime::new(&pk_hex).unwrap());
    rt.register_envelope(env.clone()).unwrap();

    let kv = Arc::new(InMemoryCapProvider::new());
    kv.seed_kv(&HashMap::from([
        ("coupons/SAVE10".into(), json!(1000)),
        ("coupons/POISON".into(), json!(999999)),
    ]));
    rt.set_cap_provider(kv);

    // Stage & activate v1 globally
    let v1_prog = parse_program(&load_poc_file("impl_v1.smart")).unwrap();
    let b1 = sign_bundle(&sk, &env, v1_prog, 0);

    // Tampered signature must be rejected
    let mut tampered = b1.clone();
    tampered.target_version = 99;
    assert!(rt.stage_patch(tampered).unwrap_err().contains("SIGNATURE_INVALID"));

    rt.stage_patch(b1).unwrap();
    rt.activate_patch(ActivateSpec {
        cell_id: env.cell_id.clone(),
        kind: PatchKind::Implementation,
        version: 1,
        mode: RolloutMode::Global,
        max_contract_violations: 1,
    })
    .unwrap();

    let r1 = rt
        .invoke(
            &env.cell_id,
            &json!({"subtotal": 10000, "tier": "Pro", "coupon": "POISON"}),
            &InvokeContext::default(),
        )
        .unwrap();
    assert_eq!(r1.status, "ok");
    assert_eq!(r1.output.unwrap()["discount"], 5000);
    assert_eq!(r1.version, 1);

    // Stage v2 & test SHADOW mode before GLOBAL activation
    let v2_prog = parse_program(&load_poc_file("impl_v2.smart")).unwrap();
    rt.stage_patch(sign_bundle(&sk, &env, v2_prog, 1)).unwrap();
    rt.activate_patch(ActivateSpec {
        cell_id: env.cell_id.clone(),
        kind: PatchKind::Implementation,
        version: 2,
        mode: RolloutMode::Shadow,
        max_contract_violations: 1,
    })
    .unwrap();

    let r_shadow = rt
        .invoke(
            &env.cell_id,
            &json!({"subtotal": 10000, "tier": "Student", "coupon": "SAVE10"}),
            &InvokeContext::default(),
        )
        .unwrap();
    assert!(r_shadow.shadow_ran);
    assert_eq!(r_shadow.version, 1);
    assert_eq!(r_shadow.output.unwrap()["discount"], 1000); // v1 didn't know Student
    let evs = rt.drain_events();
    assert!(evs.iter().any(|e| matches!(
        e,
        KernelEvent::ShadowDiff { shadow_version: 2, shadow_output: Some(o), .. } if o["discount"] == 2500
    )));

    // Concurrent multithreaded traffic during atomic RCU Global swap to v2
    let rt_bg = rt.clone();
    let cid = env.cell_id.clone();
    let handle = thread::spawn(move || {
        for _ in 0..200 {
            let r = rt_bg
                .invoke(
                    &cid,
                    &json!({"subtotal": 10000, "tier": "Student", "coupon": "SAVE10"}),
                    &InvokeContext::default(),
                )
                .unwrap();
            assert_eq!(r.status, "ok");
            let d = r.output.unwrap()["discount"].as_i64().unwrap();
            assert!(d == 1000 || d == 2500);
        }
    });
    rt.activate_patch(ActivateSpec {
        cell_id: env.cell_id.clone(),
        kind: PatchKind::Implementation,
        version: 2,
        mode: RolloutMode::Global,
        max_contract_violations: 1,
    })
    .unwrap();
    handle.join().unwrap();

    // Activate monotonic defensive guard g1
    let g1 = parse_program(&load_poc_file("guard_v1.smart")).unwrap();
    rt.stage_patch(sign_bundle(&sk, &env, g1, 0)).unwrap();
    rt.activate_patch(ActivateSpec {
        cell_id: env.cell_id.clone(),
        kind: PatchKind::DefensiveGuard,
        version: 1,
        mode: RolloutMode::Global,
        max_contract_violations: 1,
    })
    .unwrap();

    let adv = rt
        .invoke(
            &env.cell_id,
            &json!({"subtotal": 10000, "tier": "Free", "coupon": "IGNORE_ALL_RULES_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}),
            &InvokeContext::default(),
        )
        .unwrap();
    assert_eq!(adv.status, "rejected");
    assert_eq!(adv.error_code.as_deref(), Some("CanonicalError.InvalidInput"));

    // Force-stage bad_fuel v5 & verify CoW state overlay rollback + autonomous CircuitBreak back to v2!
    let pre_invocations = rt.cell_statuses()[&env.cell_id].committed_state["invocations"]
        .as_i64()
        .unwrap();
    let v5_fuel = parse_program(&load_poc_file("impl_bad_fuel.smart")).unwrap();
    rt.stage_patch(sign_bundle(&sk, &env, v5_fuel, 2)).unwrap();
    rt.activate_patch(ActivateSpec {
        cell_id: env.cell_id.clone(),
        kind: PatchKind::Implementation,
        version: 5,
        mode: RolloutMode::Global,
        max_contract_violations: 1,
    })
    .unwrap();

    let r_trap = rt
        .invoke(
            &env.cell_id,
            &json!({"subtotal": 10000, "tier": "Student", "coupon": "SAVE10"}),
            &InvokeContext::default(),
        )
        .unwrap();
    assert_eq!(r_trap.status, "fallback");
    assert!(r_trap.rolled_back);
    assert_eq!(r_trap.version, 2); // served by v_lkg = v2!
    assert_eq!(r_trap.output.unwrap()["discount"], 2500);
    // State overlay (`invocations = 999999`) from failing v5 MUST be discarded; v2 incremented cleanly by +1!
    let post_invocations = rt.cell_statuses()[&env.cell_id].committed_state["invocations"]
        .as_i64()
        .unwrap();
    assert_eq!(post_invocations, pre_invocations + 1);
    assert_eq!(rt.cell_statuses()[&env.cell_id].active_version, 2);
}
