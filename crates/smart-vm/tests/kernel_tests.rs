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
    // These are VM fixtures. The real signer is exercised by test_admission.py.
    let proof_required = prog.kind == PatchKind::Implementation && !env.ensures.is_empty();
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
            smt_proved: proof_required,
            smt_obligations: if proof_required { vec!["ensures".into()] } else { vec![] },
            unit_tests_passed: 0,
            property_fuzz_cases: 0,
            genuine_replay_pass_rate_bps: 0,
            adversarial_probes_contained: 0,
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

fn activation(cell: &str, kind: PatchKind, version: u64) -> ActivateSpec {
    ActivateSpec {
        cell_id: cell.into(),
        kind,
        version,
        mode: RolloutMode::Global,
        max_contract_violations: 1,
    }
}

fn fixture() -> (SmartRuntime, String) {
    let sk = SigningKey::from_bytes(&[42u8; 32]);
    let rt = SmartRuntime::new(&hex::encode(sk.verifying_key().to_bytes())).unwrap();
    let env = parse_envelope(&load_poc_file("envelope.smart")).unwrap();
    rt.register_envelope(env.clone()).unwrap();
    for file in ["impl_v1.smart", "impl_v2.smart", "guard_v1.smart"] {
        let prog = parse_program(&load_poc_file(file)).unwrap();
        rt.stage_patch(sign_bundle(&sk, &env, prog, 0)).unwrap();
    }
    rt.activate_patch(activation(&env.cell_id, PatchKind::Implementation, 1)).unwrap();
    (rt, env.cell_id)
}

#[test]
fn batch_composes_one_cell_in_either_order_and_rejects_partial_updates() {
    for reverse in [false, true] {
        let (rt, id) = fixture();
        let update = activation(&id, PatchKind::Implementation, 2);
        let guard = activation(&id, PatchKind::DefensiveGuard, 1);
        let before = rt.compute_world_hash();
        let invalid = activation(&id, PatchKind::DefensiveGuard, 99);
        assert!(rt.activate_patch_set(vec![update.clone(), invalid]).is_err());
        assert_eq!(rt.compute_world_hash(), before);

        let mut batch = vec![update, guard];
        if reverse {
            batch.reverse();
        }
        let published = rt.activate_patch_set(batch).unwrap();
        assert_eq!(published, rt.compute_world_hash());
        let status = &rt.cell_statuses()[&id];
        assert_eq!(status.active_version, 2);
        assert_eq!(status.lkg_version, 1);
        assert_eq!(status.guard_versions, vec![1]);
    }
}

#[test]
fn concurrent_increments_are_not_lost() {
    use std::sync::Barrier;

    struct Coupon(Barrier);
    impl smart_vm::HostCapProvider for Coupon {
        fn call(&self, _: &str, _: &[serde_json::Value]) -> Result<serde_json::Value, String> {
            self.0.wait();
            Ok(json!(1000))
        }
    }

    let (rt, id) = fixture();
    rt.activate_patch(activation(&id, PatchKind::Implementation, 2)).unwrap();
    rt.set_cap_provider(Arc::new(Coupon(Barrier::new(2))));
    thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                let input = json!({"subtotal": 10000, "tier": "Student", "coupon": "SAVE10"});
                let r = rt.invoke(&id, &input, &InvokeContext::default()).unwrap();
                assert_eq!(r.status, "ok");
                assert_eq!(r.output.unwrap()["discount"], 2500);
            });
        }
    });
    assert_eq!(rt.cell_statuses()[&id].committed_state["invocations"], 2);
}

#[test]
fn required_proof_must_be_attested_even_with_a_valid_signature() {
    let sk = SigningKey::from_bytes(&[42u8; 32]);
    let rt = SmartRuntime::new(&hex::encode(sk.verifying_key().to_bytes())).unwrap();
    let env = parse_envelope(&load_poc_file("envelope.smart")).unwrap();
    rt.register_envelope(env.clone()).unwrap();
    let prog = parse_program(&load_poc_file("impl_v1.smart")).unwrap();
    let valid = sign_bundle(&sk, &env, prog, 0);
    for missing in ["static", "taint", "proof", "obligations"] {
        let mut bundle = valid.clone();
        match missing {
            "static" => bundle.attestation.static_verified = false,
            "taint" => bundle.attestation.taint_verified = false,
            "proof" => bundle.attestation.smt_proved = false,
            _ => bundle.attestation.smt_obligations.clear(),
        }
        bundle.signature_hex = hex::encode(sk.sign(&bundle.signing_bytes()).to_bytes());
        assert!(rt.stage_patch(bundle).unwrap_err().contains("MISSING_ATTESTATION"));
    }
    rt.stage_patch(valid).unwrap();
}
