use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;
use smart_ir::{
    verify_program_against_envelope, Attestation, ContractEnvelope, IrProgram, IsolationTier,
    KeyManifest, PatchBundle, PatchKind, SecretRotationBundle, VerifierKeyEntry,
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

#[test]
fn batch_publishes_multiple_cells_atomically_and_rejects_partial_multi_cell_batches() {
    let sk = SigningKey::from_bytes(&[42u8; 32]);
    let rt = SmartRuntime::new(&hex::encode(sk.verifying_key().to_bytes())).unwrap();

    let env_a = parse_envelope(
        r#"
        envelope bench.cell_a {
            in { x: i64 }
            out { y: i64 }
            budget { fuel: 5000, mem: 4096, host_calls: 0 }
            ensures out.y >= 0
            fallback { y: 0 }
        }
        "#,
    )
    .unwrap();
    let env_b = parse_envelope(
        r#"
        envelope bench.cell_b {
            in { x: i64 }
            out { y: i64 }
            budget { fuel: 5000, mem: 4096, host_calls: 0 }
            ensures out.y >= 0
            fallback { y: 0 }
        }
        "#,
    )
    .unwrap();
    rt.register_envelope(env_a.clone()).unwrap();
    rt.register_envelope(env_b.clone()).unwrap();

    let a1 = parse_program("impl bench.cell_a v1 { return { y: in.x + 1 }; }").unwrap();
    let a2 = parse_program("impl bench.cell_a v2 { return { y: in.x + 10 }; }").unwrap();
    let b1 = parse_program("impl bench.cell_b v1 { return { y: in.x + 2 }; }").unwrap();
    let b2 = parse_program("impl bench.cell_b v2 { return { y: in.x + 20 }; }").unwrap();

    for (env, prog, parent) in [
        (&env_a, a1, 0),
        (&env_a, a2, 1),
        (&env_b, b1, 0),
        (&env_b, b2, 1),
    ] {
        rt.stage_patch(sign_bundle(&sk, env, prog, parent)).unwrap();
    }

    rt.activate_patch_set(vec![
        activation(&env_a.cell_id, PatchKind::Implementation, 1),
        activation(&env_b.cell_id, PatchKind::Implementation, 1),
    ])
    .unwrap();
    let before_hash = rt.compute_world_hash();

    // Multi-cell batch where second cell references an unstaged version must leave BOTH untouched.
    assert!(rt
        .activate_patch_set(vec![
            activation(&env_a.cell_id, PatchKind::Implementation, 2),
            activation(&env_b.cell_id, PatchKind::Implementation, 99),
        ])
        .is_err());
    assert_eq!(rt.compute_world_hash(), before_hash);
    assert_eq!(rt.cell_statuses()[&env_a.cell_id].active_version, 1);
    assert_eq!(rt.cell_statuses()[&env_b.cell_id].active_version, 1);

    // Valid multi-cell batch publishes both cells atomically together.
    let new_hash = rt
        .activate_patch_set(vec![
            activation(&env_a.cell_id, PatchKind::Implementation, 2),
            activation(&env_b.cell_id, PatchKind::Implementation, 2),
        ])
        .unwrap();
    assert_ne!(new_hash, before_hash);
    assert_eq!(rt.cell_statuses()[&env_a.cell_id].active_version, 2);
    assert_eq!(rt.cell_statuses()[&env_b.cell_id].active_version, 2);

    let ra = rt
        .invoke(&env_a.cell_id, &json!({"x": 5}), &InvokeContext::default())
        .unwrap();
    let rb = rt
        .invoke(&env_b.cell_id, &json!({"x": 5}), &InvokeContext::default())
        .unwrap();
    assert_eq!(ra.output.unwrap()["y"], 15);
    assert_eq!(rb.output.unwrap()["y"], 25);
}

#[test]
fn canary_and_scoped_rollout_modes_route_deterministically() {
    let (rt, id) = fixture();
    let req = json!({"subtotal": 10000, "tier": "Student", "coupon": null});

    // Canary at 25%: routing_key % 100 < 25 routes to v2 (discount 1500); >= 25 stays on v1 (0).
    rt.activate_patch(ActivateSpec {
        cell_id: id.clone(),
        kind: PatchKind::Implementation,
        version: 2,
        mode: RolloutMode::Canary { pct: 25 },
        max_contract_violations: 1,
    })
    .unwrap();
    for (rk, expected_v, expected_d) in [(0, 2, 1500), (24, 2, 1500), (25, 1, 0), (124, 2, 1500), (199, 1, 0)] {
        let ctx = InvokeContext {
            routing_key: rk,
            ..InvokeContext::default()
        };
        let r = rt.invoke(&id, &req, &ctx).unwrap();
        assert_eq!((r.version, r.output.unwrap()["discount"].as_i64().unwrap()), (expected_v, expected_d));
    }

    // Scoped rollout: only tenant "beta-edu" routes to v2; other tenants stay on v1.
    rt.activate_patch(ActivateSpec {
        cell_id: id.clone(),
        kind: PatchKind::Implementation,
        version: 2,
        mode: RolloutMode::Scoped {
            tenant_id: "beta-edu".into(),
        },
        max_contract_violations: 1,
    })
    .unwrap();
    let beta = rt
        .invoke(
            &id,
            &req,
            &InvokeContext {
                tenant_id: Some("beta-edu".into()),
                ..InvokeContext::default()
            },
        )
        .unwrap();
    let other = rt
        .invoke(
            &id,
            &req,
            &InvokeContext {
                tenant_id: Some("acme-prod".into()),
                ..InvokeContext::default()
            },
        )
        .unwrap();
    assert_eq!((beta.version, beta.output.unwrap()["discount"].as_i64().unwrap()), (2, 1500));
    assert_eq!((other.version, other.output.unwrap()["discount"].as_i64().unwrap()), (1, 0));
}

#[test]
fn key_manifest_rotates_and_revokes_verifier_keys() {
    let root_sk = SigningKey::from_bytes(&[1u8; 32]);
    let v1_sk = SigningKey::from_bytes(&[2u8; 32]);
    let v2_sk = SigningKey::from_bytes(&[3u8; 32]);
    let root_pk = hex::encode(root_sk.verifying_key().to_bytes());
    let v1_pk = hex::encode(v1_sk.verifying_key().to_bytes());
    let v2_pk = hex::encode(v2_sk.verifying_key().to_bytes());

    let rt = SmartRuntime::new_with_root(&root_pk, "verifier-1", &v1_pk).unwrap();
    let env = parse_envelope(&load_poc_file("envelope.smart")).unwrap();
    rt.register_envelope(env.clone()).unwrap();

    // Stage v1 signed by initial verifier-1 key.
    let mut b1 = sign_bundle(&v1_sk, &env, parse_program(&load_poc_file("impl_v1.smart")).unwrap(), 0);
    b1.key_id = "verifier-1".into();
    b1.signature_hex = hex::encode(v1_sk.sign(&b1.signing_bytes()).to_bytes());
    rt.stage_patch(b1).unwrap();

    // Rotate key manifest: revoke verifier-1 and activate verifier-2.
    let mut manifest = KeyManifest {
        manifest_version: 1,
        keys: vec![
            VerifierKeyEntry {
                key_id: "verifier-1".into(),
                pubkey_hex: v1_pk.clone(),
                revoked: true,
                not_after_ms: u64::MAX,
            },
            VerifierKeyEntry {
                key_id: "verifier-2".into(),
                pubkey_hex: v2_pk.clone(),
                revoked: false,
                not_after_ms: u64::MAX,
            },
        ],
        issued_at_ms: 1797895001000,
        root_signature_hex: String::new(),
    };
    manifest.root_signature_hex = hex::encode(root_sk.sign(&manifest.signing_bytes()).to_bytes());
    assert_eq!(rt.apply_key_manifest(manifest.clone()).unwrap(), 1);

    // Replaying the same manifest version must fail monotonically.
    assert!(rt.apply_key_manifest(manifest).unwrap_err().contains("NON_MONOTONIC_KEY_MANIFEST"));

    // Bundles signed by revoked verifier-1 are rejected.
    let mut revoked_b2 = sign_bundle(&v1_sk, &env, parse_program(&load_poc_file("impl_v2.smart")).unwrap(), 1);
    revoked_b2.key_id = "verifier-1".into();
    revoked_b2.signature_hex = hex::encode(v1_sk.sign(&revoked_b2.signing_bytes()).to_bytes());
    assert!(rt.stage_patch(revoked_b2).unwrap_err().contains("KEY_REVOKED"));

    // Bundles signed by active verifier-2 succeed.
    let mut valid_b2 = sign_bundle(&v2_sk, &env, parse_program(&load_poc_file("impl_v2.smart")).unwrap(), 1);
    valid_b2.key_id = "verifier-2".into();
    valid_b2.signature_hex = hex::encode(v2_sk.sign(&valid_b2.signing_bytes()).to_bytes());
    rt.stage_patch(valid_b2).unwrap();
    assert_eq!(rt.world_summary().key_manifest_version, 1);
    assert_eq!(rt.world_summary().active_key_ids, vec!["verifier-2".to_string()]);
}

#[test]
fn secret_rotation_supports_dual_key_overlap_and_retirement() {
    let root_sk = SigningKey::from_bytes(&[10u8; 32]);
    let ver_sk = SigningKey::from_bytes(&[11u8; 32]);
    let rt = SmartRuntime::new_with_root(
        &hex::encode(root_sk.verifying_key().to_bytes()),
        "verifier-1",
        &hex::encode(ver_sk.verifying_key().to_bytes()),
    )
    .unwrap();

    let env = parse_envelope(
        r#"
        envelope auth.hmac_token {
            in { msg: str, token: str? }
            out { signed: str, verified: bool }
            budget { fuel: 5000, mem: 4096, host_calls: 0 }
            fallback { signed: "", verified: false }
        }
        "#,
    )
    .unwrap();
    rt.register_envelope(env.clone()).unwrap();
    let prog = parse_program(
        r#"
        impl auth.hmac_token v1 {
            let signed = crypto_sign("jwt.signing", in.msg);
            let ok = false;
            if is_some(in.token) {
                ok = crypto_verify("jwt.signing", unwrap_or(in.token, ""), in.msg);
            }
            return { signed: signed, verified: ok };
        }
        "#,
    )
    .unwrap();
    let mut b = sign_bundle(&ver_sk, &env, prog, 0);
    b.key_id = "verifier-1".into();
    b.signature_hex = hex::encode(ver_sk.sign(&b.signing_bytes()).to_bytes());
    rt.stage_patch(b).unwrap();
    rt.activate_patch(activation(&env.cell_id, PatchKind::Implementation, 1)).unwrap();

    let rotate = |ver: u64, sid: &str, mat: [u8; 32], retire_prev: bool| {
        let mut frame = SecretRotationBundle {
            rotation_version: ver,
            handle_id: "jwt.signing".into(),
            secret_id: sid.into(),
            secret_material_hex: hex::encode(mat),
            retire_previous: retire_prev,
            issued_at_ms: 1797895000000 + ver,
            root_signature_hex: String::new(),
        };
        frame.root_signature_hex = hex::encode(root_sk.sign(&frame.signing_bytes()).to_bytes());
        rt.rotate_secret(frame)
    };

    // Install secret k1 and sign token_k1.
    assert_eq!(rotate(1, "k1", [0x11u8; 32], false).unwrap(), 1);
    let r1 = rt
        .invoke(&env.cell_id, &json!({"msg": "alice", "token": null}), &InvokeContext::default())
        .unwrap();
    let tok_k1 = r1.output.unwrap()["signed"].as_str().unwrap().to_string();
    assert!(tok_k1.starts_with("k1:"));

    // Rotate to k2 with dual-key overlap: k2 signs new tokens while k1 still verifies.
    assert_eq!(rotate(2, "k2", [0x22u8; 32], false).unwrap(), 2);
    let r2 = rt
        .invoke(&env.cell_id, &json!({"msg": "alice", "token": tok_k1}), &InvokeContext::default())
        .unwrap();
    let out2 = r2.output.unwrap();
    let tok_k2 = out2["signed"].as_str().unwrap().to_string();
    assert!(tok_k2.starts_with("k2:"));
    assert_eq!(out2["verified"], json!(true));

    // Rotate to k3 with retire_previous=true: k1 and k2 no longer verify; only k3 verifies.
    assert_eq!(rotate(3, "k3", [0x33u8; 32], true).unwrap(), 3);
    let r3_old = rt
        .invoke(&env.cell_id, &json!({"msg": "alice", "token": tok_k1}), &InvokeContext::default())
        .unwrap();
    let out3 = r3_old.output.unwrap();
    let tok_k3 = out3["signed"].as_str().unwrap().to_string();
    assert!(tok_k3.starts_with("k3:"));
    assert_eq!(out3["verified"], json!(false));

    let r3_cur = rt
        .invoke(&env.cell_id, &json!({"msg": "alice", "token": tok_k3}), &InvokeContext::default())
        .unwrap();
    assert_eq!(r3_cur.output.unwrap()["verified"], json!(true));
    assert!(rotate(3, "k3-dup", [0x44u8; 32], true)
        .unwrap_err()
        .contains("NON_MONOTONIC_SECRET_ROTATION"));
}
