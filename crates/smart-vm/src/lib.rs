use arc_swap::ArcSwap;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use smart_ir::{
    json_to_val, val_to_json, verify_bundle_static, BinaryOp, BuiltinFn, ContractEnvelope,
    EffectIntent, IrExpr, IrProgram, IrStmt, KeyManifest, MatchPat, PatchBundle, PatchKind,
    ResourceBudget, SecretRotationBundle, TaggedValue, Taint, UnaryOp, Val,
};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, RwLock, RwLockWriteGuard};

pub trait HostCapProvider: Send + Sync {
    fn call(&self, cap_name: &str, args: &[serde_json::Value]) -> Result<serde_json::Value, String>;
}

#[derive(Default)]
pub struct InMemoryCapProvider {
    kv: RwLock<HashMap<String, serde_json::Value>>,
}

impl InMemoryCapProvider {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_kv(&self, key: impl Into<String>, value: serde_json::Value) {
        self.kv.write().unwrap().insert(key.into(), value);
    }

    pub fn seed_kv(&self, map: &HashMap<String, serde_json::Value>) {
        let mut guard = self.kv.write().unwrap();
        for (k, v) in map {
            guard.insert(k.clone(), v.clone());
        }
    }
}

impl HostCapProvider for InMemoryCapProvider {
    fn call(&self, cap_name: &str, args: &[serde_json::Value]) -> Result<serde_json::Value, String> {
        match cap_name {
            "kv.read" => {
                let key = args
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "kv.read requires string key".to_string())?;
                Ok(self
                    .kv
                    .read()
                    .unwrap()
                    .get(key)
                    .cloned()
                    .unwrap_or(serde_json::Value::Null))
            }
            other => Err(format!("Host capability `{other}` not registered")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RolloutMode {
    Global,
    Shadow,
    Canary {
        pct: u8,
    },
    Scoped {
        tenant_id: String,
    },
    /// Continuous N-Variant Ensemble Execution with Effect Arbiter & S-OSR Deoptimization.
    Ensemble {
        #[serde(default = "default_true")]
        require_irreversible_unanimity: bool,
        #[serde(default = "default_max_violations")]
        max_divergences: u32,
    },
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivateSpec {
    pub cell_id: String,
    pub kind: PatchKind,
    pub version: u64,
    pub mode: RolloutMode,
    #[serde(default = "default_max_violations")]
    pub max_contract_violations: u32,
}

fn default_max_violations() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmittedSignal {
    pub cell_id: String,
    pub signal_name: String,
    pub fields: BTreeMap<String, serde_json::Value>,
    pub version: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event_type")]
pub enum KernelEvent {
    Signal {
        cell_id: String,
        signal_name: String,
        fields: BTreeMap<String, serde_json::Value>,
        version: u64,
        category: String,
    },
    CircuitBreak {
        cell_id: String,
        demoted_version: u64,
        reverted_to_version: u64,
        reason: String,
    },
    ShadowDiff {
        cell_id: String,
        active_version: u64,
        shadow_version: u64,
        active_output: serde_json::Value,
        shadow_output: Option<serde_json::Value>,
        shadow_error: Option<String>,
        active_fuel: u64,
        shadow_fuel: u64,
    },
    VariantDivergence {
        cell_id: String,
        baseline_version: u64,
        candidate_version: u64,
        reason: String,
        baseline_output: serde_json::Value,
        candidate_output: Option<serde_json::Value>,
        baseline_effects: Vec<EffectIntent>,
        candidate_effects: Vec<EffectIntent>,
        quarantined: bool,
    },
    KeyRingRotated {
        manifest_version: u64,
        active_key_ids: Vec<String>,
        revoked_key_ids: Vec<String>,
    },
    SecretRotated {
        handle_id: String,
        active_secret_id: String,
        dual_key_overlap: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvokeContext {
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default = "default_request_hash")]
    pub routing_key: u64,
    #[serde(default = "default_trust")]
    pub session_trust: String,
}

fn default_request_hash() -> u64 {
    0
}

fn default_trust() -> String {
    "authenticated".to_string()
}

impl Default for InvokeContext {
    fn default() -> Self {
        Self {
            tenant_id: None,
            routing_key: 0,
            session_trust: default_trust(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvokeResult {
    pub status: String, // "ok" | "fallback" | "rejected" | "so_deopt" | "error"
    pub output: Option<serde_json::Value>,
    pub error_code: Option<String>,
    pub version: u64,
    pub fuel_used: u64,
    pub guard_versions: Vec<u64>,
    pub signals: Vec<EmittedSignal>,
    #[serde(default)]
    pub committed_effects: Vec<EffectIntent>,
    pub rolled_back: bool,
    pub shadow_ran: bool,
    #[serde(default)]
    pub ensemble_verdict: Option<String>,
    #[serde(default)]
    pub world_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CellStatus {
    pub cell_id: String,
    pub spec_hash: String,
    pub min_tier: String,
    pub active_version: u64,
    pub lkg_version: u64,
    pub guard_versions: Vec<u64>,
    pub staged_versions: Vec<u64>,
    pub committed_state: BTreeMap<String, serde_json::Value>,
}

/// Append-only, hash-chained Causal History record (Axiom 2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CausalEntry {
    pub seq: u64,
    pub prev_hash: String,
    pub entry_hash: String,
    pub world_hash: String,
    pub cell_id: String,
    pub version: u64,
    pub status: String,
    pub input: serde_json::Value,
    pub output: Option<serde_json::Value>,
    pub committed_effects: Vec<EffectIntent>,
}

/// Unified Content-Addressed World Summary (Merkle Root over cells + keys + secrets).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorldSummary {
    pub world_epoch: u64,
    pub world_hash: String,
    pub key_manifest_version: u64,
    pub active_key_ids: Vec<String>,
    pub secret_handles: BTreeMap<String, String>,
    pub cells: BTreeMap<String, CellStatus>,
    pub causal_log_len: usize,
    pub causal_head_hash: String,
}

/// Portable Runtime State Snapshot for zero-downtime Ring-0 Slot A -> Slot B server handoff.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeSnapshot {
    pub world_epoch: u64,
    pub world_hash: String,
    pub cell_states: BTreeMap<String, BTreeMap<String, TaggedValue>>,
    pub causal_log: Vec<CausalEntry>,
}

#[derive(Debug, Clone)]
struct KeyRing {
    manifest_version: u64,
    keys: BTreeMap<String, (VerifyingKey, bool, u64)>,
}

#[derive(Debug, Clone)]
struct SecretSlot {
    rotation_version: u64,
    active_id: String,
    active_bytes: Vec<u8>,
    prev_id: Option<String>,
    prev_bytes: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
struct ActiveSlot {
    active: Option<Arc<IrProgram>>,
    lkg: Option<Arc<IrProgram>>,
    candidate: Option<(Arc<IrProgram>, RolloutMode, u32)>,
    guards: Vec<Arc<IrProgram>>,
    max_violations: u32,
}

struct CellEntry {
    envelope: ContractEnvelope,
    spec_hash: String,
    slot: ArcSwap<ActiveSlot>,
    staged_impls: RwLock<BTreeMap<u64, Arc<IrProgram>>>,
    staged_guards: RwLock<BTreeMap<u64, Arc<IrProgram>>>,
    highest_impl_ver: Mutex<u64>,
    highest_guard_ver: Mutex<u64>,
    committed_state: RwLock<State>,
    violation_counts: Mutex<HashMap<u64, u32>>,
    divergence_counts: Mutex<HashMap<u64, u32>>,
}

fn parse_verifying_key(pubkey_hex: &str) -> Result<VerifyingKey, String> {
    let bytes = hex::decode(pubkey_hex).map_err(|e| format!("Invalid pubkey hex: {e}"))?;
    let arr: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "Ed25519 public key must be 32 bytes".to_string())?;
    VerifyingKey::from_bytes(&arr).map_err(|e| format!("Invalid Ed25519 key: {e}"))
}

pub struct SmartRuntime {
    root_key: VerifyingKey,
    key_ring: ArcSwap<KeyRing>,
    secret_ring: ArcSwap<BTreeMap<String, SecretSlot>>,
    world_epoch: Mutex<u64>,
    cells: RwLock<HashMap<String, Arc<CellEntry>>>,
    cap_provider: RwLock<Arc<dyn HostCapProvider>>,
    events: Mutex<Vec<KernelEvent>>,
    causal_log: RwLock<Vec<CausalEntry>>,
}

impl SmartRuntime {
    /// Backwards-compatible constructor where one Ed25519 pubkey serves as both root & default verifier.
    pub fn new(pubkey_hex: &str) -> Result<Self, String> {
        Self::new_with_root(pubkey_hex, "default", pubkey_hex)
    }

    /// 2-Tier TUF constructor pinning an immutable offline Root Key and initial online Verifier Key.
    pub fn new_with_root(
        root_pubkey_hex: &str,
        initial_kid: &str,
        initial_verifier_hex: &str,
    ) -> Result<Self, String> {
        let root_key = parse_verifying_key(root_pubkey_hex)?;
        let initial_vk = parse_verifying_key(initial_verifier_hex)?;
        let mut keys = BTreeMap::new();
        keys.insert(initial_kid.to_string(), (initial_vk, false, u64::MAX));
        if initial_kid != "default" {
            keys.insert("default".to_string(), (initial_vk, false, u64::MAX));
        }
        Ok(Self {
            root_key,
            key_ring: ArcSwap::from_pointee(KeyRing {
                manifest_version: 0,
                keys,
            }),
            secret_ring: ArcSwap::from_pointee(BTreeMap::new()),
            world_epoch: Mutex::new(1),
            cells: RwLock::new(HashMap::new()),
            cap_provider: RwLock::new(Arc::new(InMemoryCapProvider::new())),
            events: Mutex::new(Vec::new()),
            causal_log: RwLock::new(Vec::new()),
        })
    }

    pub fn set_cap_provider(&self, provider: Arc<dyn HostCapProvider>) {
        *self.cap_provider.write().unwrap() = provider;
    }

    fn bump_world_epoch(&self) -> u64 {
        let mut g = self.world_epoch.lock().unwrap();
        *g += 1;
        *g
    }

    pub fn compute_world_hash(&self) -> String {
        self.hash_cells(&self.cells.read().unwrap())
    }

    fn hash_cells(&self, cells: &HashMap<String, Arc<CellEntry>>) -> String {
        let kr = self.key_ring.load();
        let sr = self.secret_ring.load();
        let mut descriptor: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        for (id, cell) in cells.iter() {
            let slot = cell.slot.load();
            descriptor.insert(
                id.clone(),
                serde_json::json!({
                    "spec_hash": cell.spec_hash,
                    "active": slot.active.as_ref().map(|p| p.version).unwrap_or(0),
                    "lkg": slot.lkg.as_ref().map(|p| p.version).unwrap_or(0),
                    "guards": slot.guards.iter().map(|g| g.version).collect::<Vec<_>>(),
                }),
            );
        }
        let sec_desc: BTreeMap<String, String> = sr
            .iter()
            .map(|(h, s)| (h.clone(), s.active_id.clone()))
            .collect();
        let view = serde_json::json!({
            "key_manifest_version": kr.manifest_version,
            "secrets": sec_desc,
            "cells": descriptor,
        });
        let mut hasher = Sha256::new();
        hasher.update(serde_json::to_vec(&view).unwrap());
        format!("world:{}", hex::encode(hasher.finalize()))
    }

    /// Zero-downtime 2-tier TUF Key Rotation / Revocation signed by the pinned Root Key.
    pub fn apply_key_manifest(&self, manifest: KeyManifest) -> Result<u64, String> {
        let sig_bytes = hex::decode(&manifest.root_signature_hex)
            .map_err(|e| format!("Bad root_signature_hex: {e}"))?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| "Root Ed25519 signature must be 64 bytes".to_string())?;
        let sig = Signature::from_bytes(&sig_arr);
        self.root_key
            .verify_strict(&manifest.signing_bytes(), &sig)
            .map_err(|e| format!("ROOT_SIGNATURE_INVALID: {e}"))?;

        let current = self.key_ring.load();
        if manifest.manifest_version <= current.manifest_version {
            return Err(format!(
                "NON_MONOTONIC_KEY_MANIFEST: {} <= {}",
                manifest.manifest_version, current.manifest_version
            ));
        }

        let mut next_keys = BTreeMap::new();
        let mut active_ids = Vec::new();
        let mut revoked_ids = Vec::new();
        for entry in &manifest.keys {
            let vk = parse_verifying_key(&entry.pubkey_hex)?;
            if entry.revoked {
                revoked_ids.push(entry.key_id.clone());
            } else {
                active_ids.push(entry.key_id.clone());
            }
            next_keys.insert(entry.key_id.clone(), (vk, entry.revoked, entry.not_after_ms));
        }

        self.key_ring.store(Arc::new(KeyRing {
            manifest_version: manifest.manifest_version,
            keys: next_keys,
        }));
        self.bump_world_epoch();
        self.events.lock().unwrap().push(KernelEvent::KeyRingRotated {
            manifest_version: manifest.manifest_version,
            active_key_ids: active_ids,
            revoked_key_ids: revoked_ids,
        });
        Ok(manifest.manifest_version)
    }

    /// Zero-downtime Opaque Secret Rotation (dual-key overlap -> clean retirement; raw secret never exposed to cells).
    pub fn rotate_secret(&self, bundle: SecretRotationBundle) -> Result<u64, String> {
        let sig_bytes = hex::decode(&bundle.root_signature_hex)
            .map_err(|e| format!("Bad root_signature_hex: {e}"))?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| "Root Ed25519 signature must be 64 bytes".to_string())?;
        let sig = Signature::from_bytes(&sig_arr);
        self.root_key
            .verify_strict(&bundle.signing_bytes(), &sig)
            .map_err(|e| format!("ROOT_SIGNATURE_INVALID: {e}"))?;

        let mat = hex::decode(&bundle.secret_material_hex)
            .map_err(|e| format!("Invalid secret_material_hex: {e}"))?;
        if mat.len() < 16 {
            return Err("Secret material must be at least 16 bytes".into());
        }

        let old_map = self.secret_ring.load_full();
        let mut next_map = (*old_map).clone();
        let prev_slot = next_map.get(&bundle.handle_id).cloned();
        if let Some(prev) = &prev_slot {
            if bundle.rotation_version <= prev.rotation_version {
                return Err(format!(
                    "NON_MONOTONIC_SECRET_ROTATION: {} <= {}",
                    bundle.rotation_version, prev.rotation_version
                ));
            }
        }

        let (prev_id, prev_bytes) = if bundle.retire_previous {
            (None, None)
        } else if let Some(prev) = prev_slot {
            (Some(prev.active_id), Some(prev.active_bytes))
        } else {
            (None, None)
        };
        let dual_overlap = prev_id.is_some();

        next_map.insert(
            bundle.handle_id.clone(),
            SecretSlot {
                rotation_version: bundle.rotation_version,
                active_id: bundle.secret_id.clone(),
                active_bytes: mat,
                prev_id,
                prev_bytes,
            },
        );
        self.secret_ring.store(Arc::new(next_map));
        self.bump_world_epoch();
        self.events.lock().unwrap().push(KernelEvent::SecretRotated {
            handle_id: bundle.handle_id,
            active_secret_id: bundle.secret_id,
            dual_key_overlap: dual_overlap,
        });
        Ok(bundle.rotation_version)
    }

    pub fn register_envelope(&self, envelope: ContractEnvelope) -> Result<String, String> {
        let spec_hash = envelope.spec_hash();
        let entry = Arc::new(CellEntry {
            envelope,
            spec_hash: spec_hash.clone(),
            slot: ArcSwap::from_pointee(ActiveSlot {
                active: None,
                lkg: None,
                candidate: None,
                guards: Vec::new(),
                max_violations: 1,
            }),
            staged_impls: RwLock::new(BTreeMap::new()),
            staged_guards: RwLock::new(BTreeMap::new()),
            highest_impl_ver: Mutex::new(0),
            highest_guard_ver: Mutex::new(0),
            committed_state: RwLock::new(BTreeMap::new()),
            violation_counts: Mutex::new(HashMap::new()),
            divergence_counts: Mutex::new(HashMap::new()),
        });
        let cell_id = entry.envelope.cell_id.clone();
        self.cells.write().unwrap().insert(cell_id, entry);
        Ok(spec_hash)
    }

    pub fn verify_signature(&self, bundle: &PatchBundle) -> Result<(), String> {
        let sig_bytes =
            hex::decode(&bundle.signature_hex).map_err(|e| format!("Bad signature hex: {e}"))?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| "Ed25519 signature must be 64 bytes".to_string())?;
        let sig = Signature::from_bytes(&sig_arr);
        let msg = bundle.signing_bytes();

        let kr = self.key_ring.load();
        let kid = if bundle.key_id.is_empty() {
            "default"
        } else {
            bundle.key_id.as_str()
        };
        let (vk, revoked, _not_after) = kr
            .keys
            .get(kid)
            .ok_or_else(|| format!("UNKNOWN_KEY_ID: `{kid}` not in active KeyRing"))?;
        if *revoked {
            return Err(format!("KEY_REVOKED: key `{kid}` has been revoked by Root KeyManifest"));
        }
        vk.verify_strict(&msg, &sig)
            .map_err(|e| format!("SIGNATURE_INVALID: {e}"))
    }

    pub fn stage_patch(&self, bundle: PatchBundle) -> Result<u64, String> {
        self.verify_signature(&bundle)?;

        let cell = self
            .cells
            .read()
            .unwrap()
            .get(&bundle.cell_id)
            .cloned()
            .ok_or_else(|| format!("UNKNOWN_CELL: `{}` not registered", bundle.cell_id))?;

        let payload_bytes = serde_json::to_vec(&bundle.payload)
            .map(|v| v.len())
            .unwrap_or(usize::MAX);
        let max_bytes = if cell.envelope.budget.max_patch_bytes > 0 {
            cell.envelope.budget.max_patch_bytes
        } else {
            smart_ir::DEFAULT_MAX_PATCH_BYTES
        };
        if payload_bytes > max_bytes {
            return Err(format!(
                "PATCH_TOO_LARGE: payload {} bytes exceeds envelope max_patch_bytes {}",
                payload_bytes, max_bytes
            ));
        }

        verify_bundle_static(&cell.envelope, &bundle).map_err(|e| e.to_string())?;

        match bundle.kind {
            PatchKind::Implementation => {
                let mut highest = cell.highest_impl_ver.lock().unwrap();
                if bundle.target_version <= *highest {
                    return Err(format!(
                        "NON_MONOTONIC_VERSION: target {} <= highest seen {}",
                        bundle.target_version, *highest
                    ));
                }
                *highest = bundle.target_version;
                cell.staged_impls
                    .write()
                    .unwrap()
                    .insert(bundle.target_version, Arc::new(bundle.payload));
            }
            PatchKind::DefensiveGuard => {
                let mut highest = cell.highest_guard_ver.lock().unwrap();
                if bundle.target_version <= *highest {
                    return Err(format!(
                        "NON_MONOTONIC_GUARD_VERSION: target {} <= highest seen {}",
                        bundle.target_version, *highest
                    ));
                }
                *highest = bundle.target_version;
                cell.staged_guards
                    .write()
                    .unwrap()
                    .insert(bundle.target_version, Arc::new(bundle.payload));
            }
        }
        Ok(bundle.target_version)
    }

    pub fn activate_patch(&self, spec: ActivateSpec) -> Result<(), String> {
        self.activate_patch_set(vec![spec]).map(|_| ())
    }

    /// Validate the entire batch and compose one next slot per cell before publishing.
    pub fn activate_patch_set(&self, specs: Vec<ActivateSpec>) -> Result<String, String> {
        let cells = self.cells.write().unwrap();
        let mut prepared = HashMap::new();
        for spec in specs {
            let cell = cells
                .get(&spec.cell_id)
                .ok_or_else(|| format!("UNKNOWN_CELL: `{}`", spec.cell_id))?;
            let next = prepared
                .entry(spec.cell_id)
                .or_insert_with(|| (*cell.slot.load_full()).clone());

            match spec.kind {
                PatchKind::Implementation => {
                    let prog = cell
                        .staged_impls
                        .read()
                        .unwrap()
                        .get(&spec.version)
                        .cloned()
                        .ok_or_else(|| format!("UNSTAGED_VERSION: impl v{}", spec.version))?;

                    match spec.mode {
                        RolloutMode::Global => {
                            if next.lkg.is_none() {
                                next.lkg = Some(prog.clone());
                            } else if let Some(prev_active) = next.active.clone() {
                                if prev_active.version != prog.version {
                                    next.lkg = Some(prev_active);
                                }
                            }
                            next.active = Some(prog);
                            next.candidate = None;
                            next.max_violations = spec.max_contract_violations.max(1);
                        }
                        mode => {
                            if next.active.is_none() {
                                return Err("Cannot activate Shadow/Canary/Scoped/Ensemble without an active baseline version".into());
                            }
                            next.candidate = Some((prog, mode, spec.max_contract_violations.max(1)));
                        }
                    }
                }
                PatchKind::DefensiveGuard => {
                    let guard = cell
                        .staged_guards
                        .read()
                        .unwrap()
                        .get(&spec.version)
                        .cloned()
                        .ok_or_else(|| format!("UNSTAGED_GUARD: g{}", spec.version))?;
                    if !next.guards.iter().any(|g| g.version == guard.version) {
                        next.guards.push(guard);
                    }
                }
            }
        }
        for (id, next) in prepared {
            cells[&id].slot.store(Arc::new(next));
        }
        let hash = self.hash_cells(&cells);
        drop(cells);
        self.bump_world_epoch();
        Ok(hash)
    }

    pub fn rollback(&self, cell_id: &str, target_version: Option<u64>) -> Result<u64, String> {
        let cells = self.cells.write().unwrap();
        let cell = cells.get(cell_id)
            .ok_or_else(|| format!("UNKNOWN_CELL: `{cell_id}`"))?;
        let old = cell.slot.load_full();
        let mut next = (*old).clone();

        let target = if let Some(v) = target_version {
            cell.staged_impls
                .read()
                .unwrap()
                .get(&v)
                .cloned()
                .ok_or_else(|| format!("VERSION_NOT_FOUND: v{v}"))?
        } else {
            next.lkg
                .clone()
                .ok_or_else(|| "NO_LKG_VERSION_AVAILABLE".to_string())?
        };
        let ver = target.version;
        next.active = Some(target);
        next.candidate = None;
        cell.slot.store(Arc::new(next));
        drop(cells);
        self.bump_world_epoch();
        Ok(ver)
    }

    pub fn probe_exec(
        &self,
        cell_id: &str,
        version: u64,
        input_json: &serde_json::Value,
    ) -> Result<InvokeResult, String> {
        let cell = self
            .cells
            .read()
            .unwrap()
            .get(cell_id)
            .cloned()
            .ok_or_else(|| format!("UNKNOWN_CELL: `{cell_id}`"))?;

        let prog = cell
            .staged_impls
            .read()
            .unwrap()
            .get(&version)
            .cloned()
            .ok_or_else(|| format!("UNSTAGED_VERSION: v{version}"))?;

        let tagged_in = build_tagged_input(&cell.envelope, input_json)?;
        let cap = self.cap_provider.read().unwrap().clone();
        let secrets = self.secret_ring.load_full();
        let mut state = StateTxn::new(&cell.committed_state);
        let wh = self.compute_world_hash();

        if let Err(e) = eval_requires(&cell.envelope, &tagged_in) {
            return Ok(InvokeResult {
                status: "rejected".into(),
                output: None,
                error_code: Some(e),
                version,
                fuel_used: 1,
                guard_versions: vec![],
                signals: vec![],
                committed_effects: vec![],
                rolled_back: false,
                shadow_ran: false,
                ensemble_verdict: None,
                world_hash: wh,
            });
        }

        let exec_res = execute_program(
            &cell.envelope,
            &prog,
            &tagged_in,
            &mut state,
            &cell.envelope.budget,
            cap.as_ref(),
            secrets.as_ref(),
            true,
        );

        match exec_res {
            Ok(done) => {
                if let Err(e) = eval_ensures(&cell.envelope, &tagged_in, &done.output) {
                    return Ok(InvokeResult {
                        status: "error".into(),
                        output: Some(done.output.to_plain_json()),
                        error_code: Some(format!("POSTCONDITION_FAILED: {e}")),
                        version,
                        fuel_used: done.fuel_used,
                        guard_versions: vec![],
                        signals: done.signals,
                        committed_effects: vec![],
                        rolled_back: false,
                        shadow_ran: false,
                        ensemble_verdict: None,
                        world_hash: wh,
                    });
                }
                Ok(InvokeResult {
                    status: "ok".into(),
                    output: Some(done.output.to_plain_json()),
                    error_code: None,
                    version,
                    fuel_used: done.fuel_used,
                    guard_versions: vec![],
                    signals: done.signals,
                    committed_effects: done.effects,
                    rolled_back: false,
                    shadow_ran: false,
                    ensemble_verdict: None,
                    world_hash: wh,
                })
            }
            Err(err) => Ok(InvokeResult {
                status: "error".into(),
                output: None,
                error_code: Some(err.code),
                version,
                fuel_used: err.fuel_used,
                guard_versions: vec![],
                signals: err.signals,
                committed_effects: vec![],
                rolled_back: false,
                shadow_ran: false,
                ensemble_verdict: None,
                world_hash: wh,
            }),
        }
    }

    pub fn invoke(
        &self,
        cell_id: &str,
        input_json: &serde_json::Value,
        ctx: &InvokeContext,
    ) -> Result<InvokeResult, String> {
        // Pin the slot and its corresponding configuration under the same read lock.
        let (cell, slot, wh) = {
            let cells = self.cells.read().unwrap();
            let cell = cells.get(cell_id)
                .ok_or_else(|| format!("UNKNOWN_CELL: `{cell_id}`"))?;
            (cell.clone(), cell.slot.load_full(), self.hash_cells(&cells))
        };
        let tagged_in = build_tagged_input(&cell.envelope, input_json)?;
        let cap = self.cap_provider.read().unwrap().clone();
        let secrets = self.secret_ring.load_full();

        // 1. Monotonic guard_chain
        let mut effective_budget = cell.envelope.budget.clone();
        let mut guard_versions = Vec::with_capacity(slot.guards.len());
        let mut all_signals: Vec<EmittedSignal> = Vec::new();
        let mut total_fuel: u64 = 0;

        for guard in &slot.guards {
            guard_versions.push(guard.version);
            match execute_guard(
                &cell.envelope,
                guard,
                &tagged_in,
                &effective_budget,
                cap.as_ref(),
                secrets.as_ref(),
            ) {
                Ok(g_out) => {
                    total_fuel += g_out.fuel_used;
                    if let Some(f) = g_out.tightened_fuel {
                        effective_budget.fuel = effective_budget.fuel.min(f);
                    }
                    if let Some(h) = g_out.tightened_host_calls {
                        effective_budget.max_host_calls = effective_budget.max_host_calls.min(h);
                    }
                    for sig in g_out.signals {
                        self.push_signal_event(&sig, "ADVERSARIAL_PROBE");
                        all_signals.push(sig);
                    }
                    if let Some(code) = g_out.rejected_code {
                        return Ok(InvokeResult {
                            status: "rejected".into(),
                            output: None,
                            error_code: Some(code),
                            version: slot.active.as_ref().map(|p| p.version).unwrap_or(0),
                            fuel_used: total_fuel,
                            guard_versions,
                            signals: all_signals,
                            committed_effects: vec![],
                            rolled_back: false,
                            shadow_ran: false,
                            ensemble_verdict: None,
                            world_hash: wh,
                        });
                    }
                }
                Err(trap) => {
                    total_fuel += trap.fuel_used;
                    return Ok(InvokeResult {
                        status: "rejected".into(),
                        output: None,
                        error_code: Some(format!("GUARD_TRAP: {}", trap.code)),
                        version: slot.active.as_ref().map(|p| p.version).unwrap_or(0),
                        fuel_used: total_fuel,
                        guard_versions,
                        signals: all_signals,
                        committed_effects: vec![],
                        rolled_back: false,
                        shadow_ran: false,
                        ensemble_verdict: None,
                        world_hash: wh,
                    });
                }
            }
        }

        // 2. Immutable envelope `requires`
        if let Err(code) = eval_requires(&cell.envelope, &tagged_in) {
            return Ok(InvokeResult {
                status: "rejected".into(),
                output: None,
                error_code: Some(code),
                version: slot.active.as_ref().map(|p| p.version).unwrap_or(0),
                fuel_used: total_fuel,
                guard_versions,
                signals: all_signals,
                committed_effects: vec![],
                rolled_back: false,
                shadow_ran: false,
                ensemble_verdict: None,
                world_hash: wh,
            });
        }

        let active_prog = match &slot.active {
            Some(p) => p.clone(),
            None => {
                let fb = Val::Record(
                    cell.envelope
                        .fallback
                        .iter()
                        .map(|(k, v)| (k.clone(), TaggedValue::clean(v.clone())))
                        .collect(),
                );
                return Ok(InvokeResult {
                    status: "fallback".into(),
                    output: Some(val_to_json(&fb)),
                    error_code: Some("NO_ACTIVE_VERSION".into()),
                    version: 0,
                    fuel_used: total_fuel,
                    guard_versions,
                    signals: all_signals,
                    committed_effects: vec![],
                    rolled_back: false,
                    shadow_ran: false,
                    ensemble_verdict: None,
                    world_hash: wh,
                });
            }
        };

        let mut state = StateTxn::new(&cell.committed_state);

        // 3. CONTINUOUS N-VARIANT ENSEMBLE EXECUTION + EFFECT ARBITER + S-OSR (Axiom 5!)
        if let Some((
            cand_prog,
            RolloutMode::Ensemble {
                require_irreversible_unanimity,
                max_divergences,
            },
            _cand_max_v,
        )) = &slot.candidate
        {
            let base_res = execute_program(
                &cell.envelope,
                &active_prog,
                &tagged_in,
                &mut state,
                &effective_budget,
                cap.as_ref(),
                secrets.as_ref(),
                false,
            );
            let cand_res = execute_program(
                &cell.envelope,
                cand_prog,
                &tagged_in,
                &mut state,
                &effective_budget,
                cap.as_ref(),
                secrets.as_ref(),
                false,
            );

            if let Ok(base_done) = base_res {
                total_fuel += base_done.fuel_used;
                let base_out_json = base_done.output.to_plain_json();
                let mut div_reason: Option<String> = None;
                let mut cand_out_opt: Option<serde_json::Value> = None;
                let mut cand_effects: Vec<EffectIntent> = vec![];

                match cand_res {
                    Ok(cand_done) => {
                        total_fuel += cand_done.fuel_used;
                        let cand_out_json = cand_done.output.to_plain_json();
                        cand_out_opt = Some(cand_out_json.clone());
                        cand_effects = cand_done.effects.clone();

                        // Check CBF ensures on candidate
                        if let Err(e) = eval_ensures(&cell.envelope, &tagged_in, &cand_done.output) {
                            div_reason = Some(format!("CANDIDATE_CBF_VIOLATION: {e}"));
                        } else {
                            // Check Irreversible Effect Unanimity at The Effect Boundary (B)!
                            let base_irrev: Vec<_> = base_done
                                .effects
                                .iter()
                                .filter(|e| e.irreversible)
                                .map(|e| (&e.effect_name, &e.fields))
                                .collect();
                            let cand_irrev: Vec<_> = cand_done
                                .effects
                                .iter()
                                .filter(|e| e.irreversible)
                                .map(|e| (&e.effect_name, &e.fields))
                                .collect();

                            if *require_irreversible_unanimity && base_irrev != cand_irrev {
                                div_reason = Some("IRREVERSIBLE_EFFECT_DISAGREEMENT".into());
                            } else if base_done.signals.is_empty() && cand_out_json != base_out_json
                            {
                                // Baseline handled input cleanly with no drift signal, yet candidate diverged!
                                div_reason = Some("KNOWN_DOMAIN_OUTPUT_DIVERGENCE".into());
                            }
                        }

                        if div_reason.is_none() {
                            // Consensus OR authorized adaptation frontier (baseline emitted drift signal, candidate resolved cleanly inside CBF!)
                            let verdict = if cand_out_json == base_out_json {
                                "consensus_agreed"
                            } else {
                                "authorized_frontier"
                            };
                            state.commit(cand_done.state_overlay)?;
                            for sig in cand_done.signals {
                                self.push_signal_event(&sig, "GENUINE_DRIFT");
                                all_signals.push(sig);
                            }
                            self.append_causal_entry(
                                &wh,
                                cell_id,
                                cand_prog.version,
                                "ok",
                                input_json,
                                Some(cand_out_json.clone()),
                                &cand_done.effects,
                            );
                            return Ok(InvokeResult {
                                status: "ok".into(),
                                output: Some(cand_out_json),
                                error_code: None,
                                version: cand_prog.version,
                                fuel_used: total_fuel,
                                guard_versions,
                                signals: all_signals,
                                committed_effects: cand_done.effects,
                                rolled_back: false,
                                shadow_ran: false,
                                ensemble_verdict: Some(verdict.into()),
                                world_hash: wh,
                            });
                        }
                    }
                    Err(trap) => {
                        total_fuel += trap.fuel_used;
                        div_reason = Some(format!("CANDIDATE_TRAP: {}", trap.code));
                    }
                }

                // SEMANTIC ON-STACK REPLACEMENT (S-OSR): Discard divergent candidate intents,
                // commit baseline v_lkg's safe effect & state, and quarantine candidate!
                state.release();
                let reason = div_reason.unwrap();
                let mut quarantined = false;
                {
                    let mut dcounts = cell.divergence_counts.lock().unwrap();
                    let c = dcounts.entry(cand_prog.version).or_insert(0);
                    *c += 1;
                    if *c >= (*max_divergences).max(1) {
                        let mut next = (*slot).clone();
                        next.candidate = None;
                        let _publication = self.cells.write().unwrap();
                        if Arc::ptr_eq(&slot, &cell.slot.load_full()) {
                            cell.slot.store(Arc::new(next));
                            quarantined = true;
                        }
                    }
                }
                self.events.lock().unwrap().push(KernelEvent::VariantDivergence {
                    cell_id: cell.envelope.cell_id.clone(),
                    baseline_version: active_prog.version,
                    candidate_version: cand_prog.version,
                    reason: reason.clone(),
                    baseline_output: base_out_json.clone(),
                    candidate_output: cand_out_opt,
                    baseline_effects: base_done.effects.clone(),
                    candidate_effects: cand_effects,
                    quarantined,
                });

                if eval_ensures(&cell.envelope, &tagged_in, &base_done.output).is_ok() {
                    state.commit(base_done.state_overlay)?;
                    self.append_causal_entry(
                        &wh,
                        cell_id,
                        active_prog.version,
                        "so_deopt",
                        input_json,
                        Some(base_out_json.clone()),
                        &base_done.effects,
                    );
                    return Ok(InvokeResult {
                        status: "so_deopt".into(),
                        output: Some(base_out_json),
                        error_code: Some(reason),
                        version: active_prog.version,
                        fuel_used: total_fuel,
                        guard_versions,
                        signals: all_signals,
                        committed_effects: base_done.effects,
                        rolled_back: quarantined,
                        shadow_ran: false,
                        ensemble_verdict: Some("so_deopt_to_baseline".into()),
                        world_hash: wh,
                    });
                }
            }
        }

        // 4. Standard Global / Shadow / Canary / Scoped routing
        let mut primary = active_prog.clone();
        let mut is_candidate = false;
        let mut max_violations = slot.max_violations;
        let mut shadow_prog: Option<Arc<IrProgram>> = None;

        if let Some((cand, mode, cand_max_v)) = &slot.candidate {
            match mode {
                RolloutMode::Shadow => shadow_prog = Some(cand.clone()),
                RolloutMode::Canary { pct } => {
                    if (ctx.routing_key % 100) < (*pct as u64) {
                        primary = cand.clone();
                        is_candidate = true;
                        max_violations = *cand_max_v;
                    }
                }
                RolloutMode::Scoped { tenant_id } => {
                    if ctx.tenant_id.as_deref() == Some(tenant_id.as_str()) {
                        primary = cand.clone();
                        is_candidate = true;
                        max_violations = *cand_max_v;
                    }
                }
                RolloutMode::Global | RolloutMode::Ensemble { .. } => {
                    primary = cand.clone();
                }
            }
        }

        let primary_res = execute_program(
            &cell.envelope,
            &primary,
            &tagged_in,
            &mut state,
            &effective_budget,
            cap.as_ref(),
            secrets.as_ref(),
            false,
        );

        let violation_reason: Option<(String, u64)> = match primary_res {
            Ok(done) => {
                total_fuel += done.fuel_used;
                match eval_ensures(&cell.envelope, &tagged_in, &done.output) {
                    Ok(()) => {
                        if shadow_prog.is_some() {
                            // Retain the pre-commit view for the read-only shadow.
                            state.snapshot = Some(state.read().clone());
                        }
                        state.commit(done.state_overlay)?;
                        for sig in done.signals {
                            self.push_signal_event(&sig, "GENUINE_DRIFT");
                            all_signals.push(sig);
                        }

                        let mut shadow_ran = false;
                        if let Some(sp) = shadow_prog {
                            shadow_ran = true;
                            let s_res = execute_program(
                                &cell.envelope,
                                &sp,
                                &tagged_in,
                                &mut state,
                                &effective_budget,
                                cap.as_ref(),
                                secrets.as_ref(),
                                true,
                            );
                            let (s_out, s_err, s_fuel) = match s_res {
                                Ok(sd) => match eval_ensures(&cell.envelope, &tagged_in, &sd.output)
                                {
                                    Ok(()) => (Some(sd.output.to_plain_json()), None, sd.fuel_used),
                                    Err(e) => (
                                        Some(sd.output.to_plain_json()),
                                        Some(format!("POSTCONDITION_FAILED: {e}")),
                                        sd.fuel_used,
                                    ),
                                },
                                Err(se) => (None, Some(se.code), se.fuel_used),
                            };
                            self.events.lock().unwrap().push(KernelEvent::ShadowDiff {
                                cell_id: cell.envelope.cell_id.clone(),
                                active_version: primary.version,
                                shadow_version: sp.version,
                                active_output: done.output.to_plain_json(),
                                shadow_output: s_out,
                                shadow_error: s_err,
                                active_fuel: done.fuel_used,
                                shadow_fuel: s_fuel,
                            });
                        }

                        let out_json = done.output.to_plain_json();
                        self.append_causal_entry(
                            &wh,
                            cell_id,
                            primary.version,
                            "ok",
                            input_json,
                            Some(out_json.clone()),
                            &done.effects,
                        );
                        return Ok(InvokeResult {
                            status: "ok".into(),
                            output: Some(out_json),
                            error_code: None,
                            version: primary.version,
                            fuel_used: total_fuel,
                            guard_versions,
                            signals: all_signals,
                            committed_effects: done.effects,
                            rolled_back: false,
                            shadow_ran,
                            ensemble_verdict: None,
                            world_hash: wh,
                        });
                    }
                    Err(e) => Some((format!("POSTCONDITION_FAILED: {e}"), done.fuel_used)),
                }
            }
            Err(trap) => {
                total_fuel += trap.fuel_used;
                Some((trap.code, trap.fuel_used))
            }
        };

        // 5. Violation / Trap path: overlay & effects NEVER committed! Circuit-break to v_lkg.
        state.release();
        let (reason, _) = violation_reason.unwrap();
        let mut rolled_back = false;
        let bad_ver = primary.version;

        {
            let mut counts = cell.violation_counts.lock().unwrap();
            let c = counts.entry(bad_ver).or_insert(0);
            *c += 1;
            let _publication = self.cells.write().unwrap();
            if *c >= max_violations && Arc::ptr_eq(&slot, &cell.slot.load_full()) {
                let mut next = (*slot).clone();
                let revert_to = if is_candidate {
                    next.candidate = None;
                    next.active.as_ref().map(|p| p.version).unwrap_or(0)
                } else if let Some(lkg) = next.lkg.clone() {
                    if lkg.version != bad_ver {
                        next.active = Some(lkg.clone());
                        lkg.version
                    } else {
                        0
                    }
                } else {
                    0
                };
                cell.slot.store(Arc::new(next));
                rolled_back = true;
                self.events.lock().unwrap().push(KernelEvent::CircuitBreak {
                    cell_id: cell.envelope.cell_id.clone(),
                    demoted_version: bad_ver,
                    reverted_to_version: revert_to,
                    reason: reason.clone(),
                });
            }
        }

        if let Some(lkg) = slot.lkg.as_ref() {
            if lkg.version != bad_ver {
                if let Ok(lkg_done) = execute_program(
                    &cell.envelope,
                    lkg,
                    &tagged_in,
                    &mut state,
                    &effective_budget,
                    cap.as_ref(),
                    secrets.as_ref(),
                    false,
                ) {
                    if eval_ensures(&cell.envelope, &tagged_in, &lkg_done.output).is_ok() {
                        state.commit(lkg_done.state_overlay)?;
                        let out_json = lkg_done.output.to_plain_json();
                        self.append_causal_entry(
                            &wh,
                            cell_id,
                            lkg.version,
                            "fallback",
                            input_json,
                            Some(out_json.clone()),
                            &lkg_done.effects,
                        );
                        return Ok(InvokeResult {
                            status: "fallback".into(),
                            output: Some(out_json),
                            error_code: Some(reason),
                            version: lkg.version,
                            fuel_used: total_fuel + lkg_done.fuel_used,
                            guard_versions,
                            signals: all_signals,
                            committed_effects: lkg_done.effects,
                            rolled_back,
                            shadow_ran: false,
                            ensemble_verdict: None,
                            world_hash: wh,
                        });
                    }
                }
            }
        }

        let fb = Val::Record(
            cell.envelope
                .fallback
                .iter()
                .map(|(k, v)| (k.clone(), TaggedValue::clean(v.clone())))
                .collect(),
        );
        Ok(InvokeResult {
            status: "fallback".into(),
            output: Some(val_to_json(&fb)),
            error_code: Some(reason),
            version: 0,
            fuel_used: total_fuel,
            guard_versions,
            signals: all_signals,
            committed_effects: vec![],
            rolled_back,
            shadow_ran: false,
            ensemble_verdict: None,
            world_hash: wh,
        })
    }

    fn append_causal_entry(
        &self,
        world_hash: &str,
        cell_id: &str,
        version: u64,
        status: &str,
        input: &serde_json::Value,
        output: Option<serde_json::Value>,
        effects: &[EffectIntent],
    ) {
        let mut log = self.causal_log.write().unwrap();
        let seq = (log.len() as u64) + 1;
        let prev_hash = log
            .last()
            .map(|e| e.entry_hash.clone())
            .unwrap_or_else(|| "genesis".to_string());
        let mut hasher = Sha256::new();
        hasher.update(prev_hash.as_bytes());
        hasher.update(world_hash.as_bytes());
        hasher.update(cell_id.as_bytes());
        hasher.update(version.to_le_bytes());
        hasher.update(serde_json::to_vec(input).unwrap_or_default());
        let entry_hash = format!("ev:{}", hex::encode(hasher.finalize()));
        log.push(CausalEntry {
            seq,
            prev_hash,
            entry_hash,
            world_hash: world_hash.to_string(),
            cell_id: cell_id.to_string(),
            version,
            status: status.to_string(),
            input: input.clone(),
            output,
            committed_effects: effects.to_vec(),
        });
    }

    fn push_signal_event(&self, sig: &EmittedSignal, category: &str) {
        self.events.lock().unwrap().push(KernelEvent::Signal {
            cell_id: sig.cell_id.clone(),
            signal_name: sig.signal_name.clone(),
            fields: sig.fields.clone(),
            version: sig.version,
            category: category.to_string(),
        });
    }

    pub fn drain_events(&self) -> Vec<KernelEvent> {
        let mut guard = self.events.lock().unwrap();
        std::mem::take(&mut *guard)
    }

    pub fn causal_history(&self) -> Vec<CausalEntry> {
        self.causal_log.read().unwrap().clone()
    }

    pub fn export_snapshot(&self) -> RuntimeSnapshot {
        let mut cell_states = BTreeMap::new();
        for (id, cell) in self.cells.read().unwrap().iter() {
            cell_states.insert(id.clone(), cell.committed_state.read().unwrap().clone());
        }
        RuntimeSnapshot {
            world_epoch: *self.world_epoch.lock().unwrap(),
            world_hash: self.compute_world_hash(),
            cell_states,
            causal_log: self.causal_log.read().unwrap().clone(),
        }
    }

    pub fn import_snapshot(&self, snap: RuntimeSnapshot) -> Result<(), String> {
        let cells = self.cells.read().unwrap();
        for (id, state) in snap.cell_states {
            if let Some(cell) = cells.get(&id) {
                *cell.committed_state.write().unwrap() = state;
            }
        }
        *self.causal_log.write().unwrap() = snap.causal_log;
        let mut ep = self.world_epoch.lock().unwrap();
        if snap.world_epoch > *ep {
            *ep = snap.world_epoch;
        }
        Ok(())
    }

    pub fn world_summary(&self) -> WorldSummary {
        let kr = self.key_ring.load();
        let sr = self.secret_ring.load();
        let log = self.causal_log.read().unwrap();
        WorldSummary {
            world_epoch: *self.world_epoch.lock().unwrap(),
            world_hash: self.compute_world_hash(),
            key_manifest_version: kr.manifest_version,
            active_key_ids: kr
                .keys
                .iter()
                .filter(|(_, (_, rev, _))| !rev)
                .map(|(k, _)| k.clone())
                .collect(),
            secret_handles: sr
                .iter()
                .map(|(h, s)| (h.clone(), s.active_id.clone()))
                .collect(),
            cells: self.cell_statuses(),
            causal_log_len: log.len(),
            causal_head_hash: log
                .last()
                .map(|e| e.entry_hash.clone())
                .unwrap_or_else(|| "genesis".to_string()),
        }
    }

    pub fn cell_statuses(&self) -> BTreeMap<String, CellStatus> {
        let mut out = BTreeMap::new();
        for (id, cell) in self.cells.read().unwrap().iter() {
            let slot = cell.slot.load_full();
            let staged_versions: Vec<u64> = cell
                .staged_impls
                .read()
                .unwrap()
                .keys()
                .copied()
                .collect();
            let committed_state = cell
                .committed_state
                .read()
                .unwrap()
                .iter()
                .map(|(k, v)| (k.clone(), v.to_plain_json()))
                .collect();
            out.insert(
                id.clone(),
                CellStatus {
                    cell_id: id.clone(),
                    spec_hash: cell.spec_hash.clone(),
                    min_tier: format!("{:?}", cell.envelope.min_tier),
                    active_version: slot.active.as_ref().map(|p| p.version).unwrap_or(0),
                    lkg_version: slot.lkg.as_ref().map(|p| p.version).unwrap_or(0),
                    guard_versions: slot.guards.iter().map(|g| g.version).collect(),
                    staged_versions,
                    committed_state,
                },
            );
        }
        out
    }
}

fn build_tagged_input(
    envelope: &ContractEnvelope,
    input_json: &serde_json::Value,
) -> Result<TaggedValue, String> {
    let obj = input_json
        .as_object()
        .ok_or_else(|| "INVALID_INPUT: expected JSON object".to_string())?;
    let mut rec = BTreeMap::new();
    for (field, spec) in &envelope.input_fields {
        let taint = if spec.tainted {
            Taint::Tainted(format!("input.{field}"))
        } else {
            Taint::Clean
        };
        match obj.get(field) {
            Some(v) if !v.is_null() => {
                rec.insert(field.clone(), json_to_val(v, taint)?);
            }
            Some(_) | None => {
                if spec.optional {
                    rec.insert(field.clone(), TaggedValue { data: Val::Null, taint });
                } else {
                    return Err(format!("MISSING_REQUIRED_FIELD: `{field}`"));
                }
            }
        }
    }
    Ok(TaggedValue::clean(Val::Record(rec)))
}

struct ExecDone {
    output: TaggedValue,
    state_overlay: BTreeMap<String, TaggedValue>,
    signals: Vec<EmittedSignal>,
    effects: Vec<EffectIntent>,
    fuel_used: u64,
}

struct GuardDone {
    rejected_code: Option<String>,
    tightened_fuel: Option<u64>,
    tightened_host_calls: Option<u32>,
    signals: Vec<EmittedSignal>,
    fuel_used: u64,
}

struct ExecTrap {
    code: String,
    fuel_used: u64,
    signals: Vec<EmittedSignal>,
}

type State = BTreeMap<String, TaggedValue>;

/// Serialize from the first state read to commit. Never hold the lock across a
/// host callback or publication. If released, validate the snapshot on commit
/// instead of replaying the callback or silently overwriting a newer result.
struct StateTxn<'a> {
    store: &'a RwLock<State>,
    guard: Option<RwLockWriteGuard<'a, State>>,
    snapshot: Option<State>,
}

impl<'a> StateTxn<'a> {
    fn new(store: &'a RwLock<State>) -> Self {
        Self {
            store,
            guard: None,
            snapshot: None,
        }
    }

    fn read(&mut self) -> &State {
        if let Some(snapshot) = &self.snapshot {
            return snapshot;
        }
        self.guard.get_or_insert_with(|| self.store.write().unwrap())
    }

    fn release(&mut self) {
        if let Some(guard) = self.guard.take() {
            self.snapshot = Some(guard.clone());
        }
    }

    fn commit(&mut self, overlay: State) -> Result<(), String> {
        let lock = self.guard.take();
        if !overlay.is_empty() {
            let mut current = lock.unwrap_or_else(|| self.store.write().unwrap());
            if self.snapshot.as_ref().is_some_and(|old| old != &*current) {
                return Err("STATE_CONFLICT: cell changed during evaluation".into());
            }
            current.extend(overlay);
        }
        Ok(())
    }
}

struct VmState<'a, 'cell> {
    envelope: &'a ContractEnvelope,
    version: u64,
    vars: HashMap<String, TaggedValue>,
    state: Option<&'a mut StateTxn<'cell>>,
    state_overlay: BTreeMap<String, TaggedValue>,
    budget: ResourceBudget,
    fuel_used: u64,
    mem_used: usize,
    host_calls_used: u32,
    cap_provider: &'a dyn HostCapProvider,
    secret_ring: &'a BTreeMap<String, SecretSlot>,
    signals: Vec<EmittedSignal>,
    effects: Vec<EffectIntent>,
    read_only: bool,
    tightened_fuel: Option<u64>,
    tightened_host_calls: Option<u32>,
    rejected_code: Option<String>,
    return_value: Option<TaggedValue>,
}

impl VmState<'_, '_> {
    fn charge_fuel(&mut self, cost: u64) -> Result<(), String> {
        self.fuel_used = self.fuel_used.saturating_add(cost);
        if self.fuel_used > self.budget.fuel {
            return Err("OutOfFuel".into());
        }
        Ok(())
    }

    fn charge_mem(&mut self, bytes: usize) -> Result<(), String> {
        self.mem_used = self.mem_used.saturating_add(bytes);
        if self.mem_used > self.budget.max_mem_bytes {
            return Err("HeapLimitExceeded".into());
        }
        Ok(())
    }

    fn exec_stmts(&mut self, stmts: &[IrStmt]) -> Result<(), String> {
        for stmt in stmts {
            if self.return_value.is_some() || self.rejected_code.is_some() {
                return Ok(());
            }
            self.charge_fuel(1)?;
            match stmt {
                IrStmt::Let {
                    name,
                    require_clean,
                    expr,
                } => {
                    let val = self.eval_expr(expr)?;
                    if *require_clean && val.taint.is_tainted() {
                        return Err(format!("TaintViolation: `{name}` requires Clean value"));
                    }
                    self.charge_mem(32)?;
                    self.vars.insert(name.clone(), val);
                }
                IrStmt::Assign { name, expr } => {
                    let val = self.eval_expr(expr)?;
                    self.vars.insert(name.clone(), val);
                }
                IrStmt::If {
                    cond,
                    then_body,
                    else_body,
                } => {
                    let c = self.eval_expr(cond)?;
                    if as_bool(&c)? {
                        self.exec_stmts(then_body)?;
                    } else {
                        self.exec_stmts(else_body)?;
                    }
                }
                IrStmt::ForLimit {
                    var,
                    start,
                    end,
                    limit,
                    body,
                } => {
                    let s = as_int(&self.eval_expr(start)?)?;
                    let e = as_int(&self.eval_expr(end)?)?;
                    let mut iters: u64 = 0;
                    let mut i = s;
                    while i < e {
                        if iters >= *limit {
                            return Err("LoopLimitExceeded".into());
                        }
                        self.charge_fuel(2)?;
                        self.vars.insert(var.clone(), TaggedValue::clean(Val::Int(i)));
                        self.exec_stmts(body)?;
                        if self.return_value.is_some() || self.rejected_code.is_some() {
                            return Ok(());
                        }
                        i = i.saturating_add(1);
                        iters += 1;
                    }
                }
                IrStmt::StateSet { key, expr } => {
                    let val = self.eval_expr(expr)?;
                    if !self.read_only {
                        self.charge_mem(key.len() + 32)?;
                        self.state_overlay.insert(key.clone(), val);
                    }
                }
                IrStmt::EmitSignal { name, fields } => {
                    if !self.envelope.signals.contains_key(name) {
                        return Err(format!("UndeclaredSignal: `{name}`"));
                    }
                    let mut out_fields = BTreeMap::new();
                    for (k, expr) in fields {
                        let v = self.eval_expr(expr)?;
                        if v.taint.is_tainted() {
                            return Err(format!("TaintViolation: signal `{name}.{k}` received tainted value"));
                        }
                        out_fields.insert(k.clone(), v.to_plain_json());
                    }
                    self.signals.push(EmittedSignal {
                        cell_id: self.envelope.cell_id.clone(),
                        signal_name: name.clone(),
                        fields: out_fields,
                        version: self.version,
                    });
                }
                IrStmt::EmitEffect {
                    name,
                    irreversible,
                    fields,
                } => {
                    let grant = self
                        .envelope
                        .effects
                        .iter()
                        .find(|g| g.name == *name)
                        .ok_or_else(|| format!("EffectDenied: `{name}`"))?;
                    let all_clean = grant.require_clean_fields.iter().any(|f| f == "*");
                    let mut out_fields = BTreeMap::new();
                    for (k, expr) in fields {
                        let v = self.eval_expr(expr)?;
                        let needs_clean =
                            all_clean || grant.require_clean_fields.iter().any(|f| f == k);
                        if needs_clean && v.taint.is_tainted() {
                            return Err(format!(
                                "TaintViolation: effect `{name}.{k}` requires Clean value"
                            ));
                        }
                        out_fields.insert(k.clone(), v.to_plain_json());
                    }
                    self.effects.push(EffectIntent {
                        cell_id: self.envelope.cell_id.clone(),
                        version: self.version,
                        effect_name: name.clone(),
                        irreversible: *irreversible || grant.irreversible,
                        fields: out_fields,
                    });
                }
                IrStmt::TightenBudget {
                    fuel,
                    max_host_calls,
                } => {
                    if let Some(f) = fuel {
                        self.tightened_fuel = Some(
                            self.tightened_fuel
                                .map(|prev| prev.min(*f))
                                .unwrap_or(*f)
                                .min(self.envelope.budget.fuel),
                        );
                    }
                    if let Some(h) = max_host_calls {
                        self.tightened_host_calls = Some(
                            self.tightened_host_calls
                                .map(|prev| prev.min(*h))
                                .unwrap_or(*h)
                                .min(self.envelope.budget.max_host_calls),
                        );
                    }
                }
                IrStmt::Reject { code } => {
                    self.rejected_code = Some(code.clone());
                    return Ok(());
                }
                IrStmt::Return(expr) => {
                    let v = self.eval_expr(expr)?;
                    self.return_value = Some(v);
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn eval_expr(&mut self, expr: &IrExpr) -> Result<TaggedValue, String> {
        self.charge_fuel(1)?;
        match expr {
            IrExpr::LitInt(n) => Ok(TaggedValue::clean(Val::Int(*n))),
            IrExpr::LitBool(b) => Ok(TaggedValue::clean(Val::Bool(*b))),
            IrExpr::LitStr(s) => Ok(TaggedValue::clean(Val::Str(s.clone()))),
            IrExpr::LitNull => Ok(TaggedValue::clean(Val::Null)),
            IrExpr::Var(name) => self
                .vars
                .get(name)
                .cloned()
                .ok_or_else(|| format!("UndefinedVar: `{name}`")),
            IrExpr::Field { target, field } => {
                let tv = self.eval_expr(target)?;
                match tv.data {
                    Val::Record(map) => {
                        let inner = map
                            .get(field)
                            .cloned()
                            .ok_or_else(|| format!("UnknownField: `{field}`"))?;
                        Ok(TaggedValue {
                            taint: tv.taint.join(&inner.taint),
                            data: inner.data,
                        })
                    }
                    _ => Err(format!("FieldAccessOnNonRecord: `.{field}`")),
                }
            }
            IrExpr::List(items) => {
                let mut out = Vec::with_capacity(items.len());
                let mut joined = Taint::Clean;
                for it in items {
                    let v = self.eval_expr(it)?;
                    joined = joined.join(&v.taint);
                    out.push(v);
                }
                self.charge_mem(out.len() * 24)?;
                Ok(TaggedValue {
                    data: Val::List(out),
                    taint: joined,
                })
            }
            IrExpr::Record(fields) => {
                let mut map = BTreeMap::new();
                for (k, e) in fields {
                    map.insert(k.clone(), self.eval_expr(e)?);
                }
                self.charge_mem(map.len() * 32)?;
                Ok(TaggedValue::clean(Val::Record(map)))
            }
            IrExpr::Unary { op, expr } => {
                let v = self.eval_expr(expr)?;
                match op {
                    UnaryOp::Neg => Ok(TaggedValue {
                        data: Val::Int(as_int(&v)?.checked_neg().ok_or("IntOverflow")?),
                        taint: v.taint,
                    }),
                    UnaryOp::Not => Ok(TaggedValue {
                        data: Val::Bool(!as_bool(&v)?),
                        taint: v.taint,
                    }),
                }
            }
            IrExpr::Binary { op, lhs, rhs } => {
                if matches!(op, BinaryOp::And) {
                    let l = self.eval_expr(lhs)?;
                    if !as_bool(&l)? {
                        return Ok(TaggedValue {
                            data: Val::Bool(false),
                            taint: l.taint,
                        });
                    }
                    let r = self.eval_expr(rhs)?;
                    return Ok(TaggedValue {
                        data: Val::Bool(as_bool(&r)?),
                        taint: l.taint.join(&r.taint),
                    });
                }
                if matches!(op, BinaryOp::Or) {
                    let l = self.eval_expr(lhs)?;
                    if as_bool(&l)? {
                        return Ok(TaggedValue {
                            data: Val::Bool(true),
                            taint: l.taint,
                        });
                    }
                    let r = self.eval_expr(rhs)?;
                    return Ok(TaggedValue {
                        data: Val::Bool(as_bool(&r)?),
                        taint: l.taint.join(&r.taint),
                    });
                }

                let l = self.eval_expr(lhs)?;
                let r = self.eval_expr(rhs)?;
                let taint = l.taint.join(&r.taint);
                let data = match op {
                    BinaryOp::Add => match (&l.data, &r.data) {
                        (Val::Int(a), Val::Int(b)) => {
                            Val::Int(a.checked_add(*b).ok_or("IntOverflow")?)
                        }
                        (Val::Str(a), Val::Str(b)) => {
                            self.charge_mem(a.len() + b.len())?;
                            Val::Str(format!("{a}{b}"))
                        }
                        _ => return Err("TypeError: `+` requires Int+Int or Str+Str".into()),
                    },
                    BinaryOp::Concat => match (&l.data, &r.data) {
                        (Val::Str(a), Val::Str(b)) => {
                            self.charge_mem(a.len() + b.len())?;
                            Val::Str(format!("{a}{b}"))
                        }
                        _ => return Err("TypeError: concat requires strings".into()),
                    },
                    BinaryOp::Sub => Val::Int(as_int(&l)?.checked_sub(as_int(&r)?).ok_or("IntOverflow")?),
                    BinaryOp::Mul => Val::Int(as_int(&l)?.checked_mul(as_int(&r)?).ok_or("IntOverflow")?),
                    BinaryOp::Div => {
                        let b = as_int(&r)?;
                        if b == 0 { return Err("DivisionByZero".into()); }
                        Val::Int(as_int(&l)?.checked_div(b).ok_or("IntOverflow")?)
                    }
                    BinaryOp::Mod => {
                        let b = as_int(&r)?;
                        if b == 0 { return Err("DivisionByZero".into()); }
                        Val::Int(as_int(&l)? % b)
                    }
                    BinaryOp::Eq => Val::Bool(l.data == r.data),
                    BinaryOp::Ne => Val::Bool(l.data != r.data),
                    BinaryOp::Lt => Val::Bool(as_int(&l)? < as_int(&r)?),
                    BinaryOp::Le => Val::Bool(as_int(&l)? <= as_int(&r)?),
                    BinaryOp::Gt => Val::Bool(as_int(&l)? > as_int(&r)?),
                    BinaryOp::Ge => Val::Bool(as_int(&l)? >= as_int(&r)?),
                    BinaryOp::And | BinaryOp::Or => unreachable!(),
                };
                Ok(TaggedValue { data, taint })
            }
            IrExpr::CallBuiltin { func, args } => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.eval_expr(a)?);
                }
                eval_builtin(func, &vals, self.secret_ring)
            }
            IrExpr::CallCap { cap, args } => {
                let grant = self
                    .envelope
                    .caps
                    .iter()
                    .find(|g| g.name == *cap)
                    .ok_or_else(|| format!("CapabilityDenied: `{cap}`"))?;
                self.host_calls_used += 1;
                if self.host_calls_used > self.budget.max_host_calls {
                    return Err("HostCallLimitExceeded".into());
                }
                self.charge_fuel(10)?;
                let mut plain_args = Vec::with_capacity(args.len());
                for (idx, a) in args.iter().enumerate() {
                    let v = self.eval_expr(a)?;
                    if grant.require_clean && v.taint.is_tainted() {
                        return Err(format!(
                            "TaintViolation: capability `{cap}` arg #{idx} is tainted"
                        ));
                    }
                    if idx == 0 {
                        if let Some(prefix) = &grant.arg_prefix {
                            if let Val::Str(s) = &v.data {
                                if !s.starts_with(prefix) {
                                    return Err(format!(
                                        "CapabilityScopeDenied: `{cap}` arg `{s}` missing required prefix `{prefix}`"
                                    ));
                                }
                            } else {
                                return Err(format!(
                                    "CapabilityScopeDenied: `{cap}` requires string prefix `{prefix}`"
                                ));
                            }
                        }
                    }
                    plain_args.push(v.to_plain_json());
                }
                if let Some(state) = &mut self.state {
                    state.release();
                }
                let res = self.cap_provider.call(cap, &plain_args)?;
                json_to_val(&res, Taint::Clean)
            }
            IrExpr::StateGet(key) => {
                if let Some(v) = self.state_overlay.get(key) {
                    Ok(v.clone())
                } else {
                    let value = self.state.as_mut().and_then(|s| s.read().get(key)).cloned();
                    Ok(value.unwrap_or_else(|| TaggedValue::clean(Val::Null)))
                }
            }
            IrExpr::MatchExpr {
                scrutinee,
                arms,
                default,
            } => {
                let sv = self.eval_expr(scrutinee)?;
                for (pat, stmts, expr) in arms {
                    if pat_matches(pat, &sv.data) {
                        self.exec_stmts(stmts)?;
                        return self.eval_expr(expr);
                    }
                }
                if let Some((stmts, expr)) = default {
                    self.exec_stmts(stmts)?;
                    return self.eval_expr(expr);
                }
                Err("NonExhaustiveMatch".into())
            }
        }
    }
}

fn pat_matches(pat: &MatchPat, val: &Val) -> bool {
    match (pat, val) {
        (MatchPat::Int(a), Val::Int(b)) => a == b,
        (MatchPat::Bool(a), Val::Bool(b)) => a == b,
        (MatchPat::Str(a), Val::Str(b)) => a == b,
        (MatchPat::Null, Val::Null) => true,
        _ => false,
    }
}

fn as_int(v: &TaggedValue) -> Result<i64, String> {
    match v.data {
        Val::Int(n) => Ok(n),
        _ => Err(format!("TypeError: expected Int, got {:?}", v.data)),
    }
}

fn as_bool(v: &TaggedValue) -> Result<bool, String> {
    match v.data {
        Val::Bool(b) => Ok(b),
        _ => Err(format!("TypeError: expected Bool, got {:?}", v.data)),
    }
}

fn as_str(v: &TaggedValue) -> Result<&str, String> {
    match &v.data {
        Val::Str(s) => Ok(s.as_str()),
        _ => Err(format!("TypeError: expected Str, got {:?}", v.data)),
    }
}

fn keyed_mac(secret: &[u8], msg: &str) -> String {
    let mut h = Sha256::new();
    h.update(secret);
    h.update(b":");
    h.update(msg.as_bytes());
    hex::encode(h.finalize())
}

fn ct_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn eval_builtin(
    func: &BuiltinFn,
    args: &[TaggedValue],
    secret_ring: &BTreeMap<String, SecretSlot>,
) -> Result<TaggedValue, String> {
    match func {
        BuiltinFn::Clamp => {
            if args.len() != 3 { return Err("clamp expects 3 args".into()); }
            let x = as_int(&args[0])?;
            let lo = as_int(&args[1])?;
            let hi = as_int(&args[2])?;
            let clamped = if lo <= hi { x.clamp(lo, hi) } else { lo };
            Ok(TaggedValue {
                data: Val::Int(clamped),
                taint: args[0].taint.join(&args[1].taint).join(&args[2].taint),
            })
        }
        BuiltinFn::Min => {
            if args.len() != 2 { return Err("min expects 2 args".into()); }
            Ok(TaggedValue {
                data: Val::Int(as_int(&args[0])?.min(as_int(&args[1])?)),
                taint: args[0].taint.join(&args[1].taint),
            })
        }
        BuiltinFn::Max => {
            if args.len() != 2 { return Err("max expects 2 args".into()); }
            Ok(TaggedValue {
                data: Val::Int(as_int(&args[0])?.max(as_int(&args[1])?)),
                taint: args[0].taint.join(&args[1].taint),
            })
        }
        BuiltinFn::Len => {
            if args.len() != 1 { return Err("len expects 1 arg".into()); }
            let n = match &args[0].data {
                Val::Str(s) => s.chars().count() as i64,
                Val::List(v) => v.len() as i64,
                Val::Null => 0,
                _ => return Err("len expects Str, List, or Null".into()),
            };
            Ok(TaggedValue::clean(Val::Int(n)))
        }
        BuiltinFn::ByteLen => {
            if args.len() != 1 { return Err("byte_len expects 1 arg".into()); }
            let n = match &args[0].data {
                Val::Str(s) => s.len() as i64,
                Val::Null => 0,
                _ => return Err("byte_len expects Str or Null".into()),
            };
            Ok(TaggedValue::clean(Val::Int(n)))
        }
        BuiltinFn::IsAscii => {
            if args.len() != 1 { return Err("is_ascii expects 1 arg".into()); }
            let ok = match &args[0].data {
                Val::Str(s) => s.is_ascii(),
                Val::Null => true,
                _ => return Err("is_ascii expects Str or Null".into()),
            };
            Ok(TaggedValue::clean(Val::Bool(ok)))
        }
        BuiltinFn::SanitizeAlnum => {
            if args.len() != 2 { return Err("sanitize_alnum expects (str, max_len)".into()); }
            let max_len = as_int(&args[1])?.max(0) as usize;
            match &args[0].data {
                Val::Str(s) => {
                    if !s.is_empty()
                        && s.len() <= max_len
                        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    {
                        Ok(TaggedValue::clean(Val::Str(s.clone())))
                    } else {
                        Ok(TaggedValue::clean(Val::Null))
                    }
                }
                Val::Null => Ok(TaggedValue::clean(Val::Null)),
                _ => Err("sanitize_alnum expects Str".into()),
            }
        }
        BuiltinFn::SanitizeUrl => {
            if args.len() != 1 { return Err("sanitize_url expects 1 arg".into()); }
            match &args[0].data {
                Val::Str(s) => {
                    let clean_scheme = s.starts_with("https://") || s.starts_with('/');
                    let no_bad_chars = !s.contains('"')
                        && !s.contains('\'')
                        && !s.contains('<')
                        && !s.contains('>')
                        && !s.contains("javascript:")
                        && s.is_ascii()
                        && s.len() <= 200;
                    if clean_scheme && no_bad_chars {
                        Ok(TaggedValue::clean(Val::Str(s.clone())))
                    } else {
                        Ok(TaggedValue::clean(Val::Null))
                    }
                }
                Val::Null => Ok(TaggedValue::clean(Val::Null)),
                _ => Err("sanitize_url expects Str".into()),
            }
        }
        BuiltinFn::StartsWith => {
            if args.len() != 2 { return Err("starts_with expects 2 args".into()); }
            Ok(TaggedValue {
                data: Val::Bool(as_str(&args[0])?.starts_with(as_str(&args[1])?)),
                taint: args[0].taint.join(&args[1].taint),
            })
        }
        BuiltinFn::Contains => {
            if args.len() != 2 { return Err("contains expects 2 args".into()); }
            Ok(TaggedValue {
                data: Val::Bool(as_str(&args[0])?.contains(as_str(&args[1])?)),
                taint: args[0].taint.join(&args[1].taint),
            })
        }
        BuiltinFn::Classify => {
            if args.len() != 1 { return Err("classify expects 1 arg".into()); }
            let class = match &args[0].data {
                Val::Str(s) if s.is_empty() => "empty",
                Val::Str(s) if !s.is_ascii() => "non_ascii",
                Val::Str(s) if s.bytes().all(|b| b.is_ascii_alphabetic()) => "alpha",
                Val::Str(s) if s.bytes().all(|b| b.is_ascii_digit()) => "numeric",
                Val::Str(s) if s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') => "alnum",
                Val::Str(_) => "symbols",
                Val::Null => "null",
                _ => "other",
            };
            Ok(TaggedValue::clean(Val::Str(class.to_string())))
        }
        BuiltinFn::IsSome => {
            if args.len() != 1 { return Err("is_some expects 1 arg".into()); }
            Ok(TaggedValue::clean(Val::Bool(!matches!(args[0].data, Val::Null))))
        }
        BuiltinFn::UnwrapOr => {
            if args.len() != 2 { return Err("unwrap_or expects 2 args".into()); }
            if matches!(args[0].data, Val::Null) {
                Ok(args[1].clone())
            } else {
                Ok(args[0].clone())
            }
        }
        BuiltinFn::CryptoSign => {
            if args.len() != 2 { return Err("crypto_sign expects (handle_id, clean_msg)".into()); }
            if args[0].taint.is_tainted() || args[1].taint.is_tainted() {
                return Err("TaintViolation: crypto_sign requires Clean args".into());
            }
            let handle = as_str(&args[0])?;
            let msg = as_str(&args[1])?;
            let slot = secret_ring
                .get(handle)
                .ok_or_else(|| format!("SECRET_HANDLE_NOT_FOUND: `{handle}`"))?;
            let mac = keyed_mac(&slot.active_bytes, msg);
            Ok(TaggedValue::clean(Val::Str(format!("{}:{mac}", slot.active_id))))
        }
        BuiltinFn::CryptoVerify => {
            if args.len() != 3 {
                return Err("crypto_verify expects (handle_id, token, msg)".into());
            }
            let handle = as_str(&args[0])?;
            let token = as_str(&args[1])?;
            let msg = as_str(&args[2])?;
            let Some(slot) = secret_ring.get(handle) else {
                return Ok(TaggedValue::clean(Val::Bool(false)));
            };
            let Some((sid, mac_hex)) = token.split_once(':') else {
                return Ok(TaggedValue::clean(Val::Bool(false)));
            };
            if sid == slot.active_id {
                let expected = keyed_mac(&slot.active_bytes, msg);
                return Ok(TaggedValue::clean(Val::Bool(ct_eq(mac_hex, &expected))));
            }
            if let (Some(pid), Some(pbytes)) = (&slot.prev_id, &slot.prev_bytes) {
                if sid == pid {
                    let expected = keyed_mac(pbytes, msg);
                    return Ok(TaggedValue::clean(Val::Bool(ct_eq(mac_hex, &expected))));
                }
            }
            Ok(TaggedValue::clean(Val::Bool(false)))
        }
    }
}

fn eval_requires(envelope: &ContractEnvelope, input: &TaggedValue) -> Result<(), String> {
    let empty_secrets = BTreeMap::new();
    let noop = InMemoryCapProvider::new();
    let mut vm = VmState {
        envelope,
        version: 0,
        vars: HashMap::from([("in".to_string(), input.clone())]),
        state: None,
        state_overlay: BTreeMap::new(),
        budget: ResourceBudget {
            fuel: 10_000,
            max_mem_bytes: 65_536,
            max_host_calls: 0, max_patch_bytes: smart_ir::DEFAULT_MAX_PATCH_BYTES ,
        },
        fuel_used: 0,
        mem_used: 0,
        host_calls_used: 0,
        cap_provider: &noop,
        secret_ring: &empty_secrets,
        signals: vec![],
        effects: vec![],
        read_only: true,
        tightened_fuel: None,
        tightened_host_calls: None,
        rejected_code: None,
        return_value: None,
    };
    for (idx, req) in envelope.requires.iter().enumerate() {
        let res = vm.eval_expr(req)?;
        if !as_bool(&res)? {
            return Err(format!("PRECONDITION_FAILED: requires[{idx}]"));
        }
    }
    Ok(())
}

fn eval_ensures(
    envelope: &ContractEnvelope,
    input: &TaggedValue,
    output: &TaggedValue,
) -> Result<(), String> {
    let empty_secrets = BTreeMap::new();
    let noop = InMemoryCapProvider::new();
    let mut vm = VmState {
        envelope,
        version: 0,
        vars: HashMap::from([
            ("in".to_string(), input.clone()),
            ("out".to_string(), output.clone()),
        ]),
        state: None,
        state_overlay: BTreeMap::new(),
        budget: ResourceBudget {
            fuel: 10_000,
            max_mem_bytes: 65_536,
            max_host_calls: 0, max_patch_bytes: smart_ir::DEFAULT_MAX_PATCH_BYTES ,
        },
        fuel_used: 0,
        mem_used: 0,
        host_calls_used: 0,
        cap_provider: &noop,
        secret_ring: &empty_secrets,
        signals: vec![],
        effects: vec![],
        read_only: true,
        tightened_fuel: None,
        tightened_host_calls: None,
        rejected_code: None,
        return_value: None,
    };
    for (idx, ens) in envelope.ensures.iter().enumerate() {
        let res = vm.eval_expr(ens)?;
        if !as_bool(&res)? {
            return Err(format!("ensures[{idx}] returned false"));
        }
    }
    Ok(())
}

fn execute_program(
    envelope: &ContractEnvelope,
    prog: &IrProgram,
    input: &TaggedValue,
    state: &mut StateTxn<'_>,
    budget: &ResourceBudget,
    cap_provider: &dyn HostCapProvider,
    secret_ring: &BTreeMap<String, SecretSlot>,
    read_only: bool,
) -> Result<ExecDone, ExecTrap> {
    let mut vm = VmState {
        envelope,
        version: prog.version,
        vars: HashMap::from([("in".to_string(), input.clone())]),
        state: Some(state),
        state_overlay: BTreeMap::new(),
        budget: budget.clone(),
        fuel_used: 0,
        mem_used: 0,
        host_calls_used: 0,
        cap_provider,
        secret_ring,
        signals: Vec::new(),
        effects: Vec::new(),
        read_only,
        tightened_fuel: None,
        tightened_host_calls: None,
        rejected_code: None,
        return_value: None,
    };
    if let Err(code) = vm.exec_stmts(&prog.body) {
        return Err(ExecTrap {
            code,
            fuel_used: vm.fuel_used,
            signals: vm.signals,
        });
    }
    if let Some(code) = vm.rejected_code {
        return Err(ExecTrap {
            code,
            fuel_used: vm.fuel_used,
            signals: vm.signals,
        });
    }
    let output = vm.return_value.ok_or_else(|| ExecTrap {
        code: "NO_RETURN_VALUE".into(),
        fuel_used: vm.fuel_used,
        signals: vm.signals.clone(),
    })?;
    Ok(ExecDone {
        output,
        state_overlay: vm.state_overlay,
        signals: vm.signals,
        effects: vm.effects,
        fuel_used: vm.fuel_used,
    })
}

fn execute_guard(
    envelope: &ContractEnvelope,
    guard: &IrProgram,
    input: &TaggedValue,
    budget: &ResourceBudget,
    cap_provider: &dyn HostCapProvider,
    secret_ring: &BTreeMap<String, SecretSlot>,
) -> Result<GuardDone, ExecTrap> {
    let mut vm = VmState {
        envelope,
        version: guard.version,
        vars: HashMap::from([("in".to_string(), input.clone())]),
        state: None,
        state_overlay: BTreeMap::new(),
        budget: budget.clone(),
        fuel_used: 0,
        mem_used: 0,
        host_calls_used: 0,
        cap_provider,
        secret_ring,
        signals: Vec::new(),
        effects: Vec::new(),
        read_only: true,
        tightened_fuel: None,
        tightened_host_calls: None,
        rejected_code: None,
        return_value: None,
    };
    if let Err(code) = vm.exec_stmts(&guard.body) {
        return Err(ExecTrap {
            code,
            fuel_used: vm.fuel_used,
            signals: vm.signals,
        });
    }
    Ok(GuardDone {
        rejected_code: vm.rejected_code,
        tightened_fuel: vm.tightened_fuel,
        tightened_host_calls: vm.tightened_host_calls,
        signals: vm.signals,
        fuel_used: vm.fuel_used,
    })
}


#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use smart_ir::{Attestation, IrExpr, IrProgram, IrStmt, IsolationTier, PatchKind, ResourceBudget};
    use std::collections::BTreeMap;

    #[test]
    fn state_change_while_unlocked_rejects_the_stale_overlay() {
        let store = RwLock::new(State::new());
        let mut txn = StateTxn::new(&store);
        assert!(txn.read().is_empty());
        txn.release();
        let mut newer = State::new();
        newer.insert("n".into(), TaggedValue::clean(Val::Int(2)));
        StateTxn::new(&store).commit(newer.clone()).unwrap();

        let stale = State::from([("n".into(), TaggedValue::clean(Val::Int(1)))]);
        assert!(txn.commit(stale).unwrap_err().starts_with("STATE_CONFLICT"));
        assert_eq!(*store.read().unwrap(), newer);
    }

    #[test]
    fn test_max_patch_bytes_enforced() {
        let sk = SigningKey::from_bytes(&[7u8; 32]);
        let pk_hex = hex::encode(sk.verifying_key().to_bytes());
        let rt = SmartRuntime::new(&pk_hex).unwrap();

        let env = ContractEnvelope {
            cell_id: "test.size_cap".into(),
            input_fields: Default::default(),
            output_fields: Default::default(),
            caps: vec![],
            effects: vec![],
            budget: ResourceBudget {
                fuel: 1000,
                max_mem_bytes: 4096,
                max_host_calls: 0,
                max_patch_bytes: 128,
            },
            min_tier: IsolationTier::Tier0,
            requires: vec![],
            ensures: vec![],
            signals: Default::default(),
            fallback: Default::default(),
        };
        let spec_hash = rt.register_envelope(env).unwrap();

        let mut rec = BTreeMap::new();
        rec.insert("msg".into(), IrExpr::LitStr("A".repeat(512)));
        let big_payload = IrProgram {
            cell_id: "test.size_cap".into(),
            version: 1,
            kind: PatchKind::Implementation,
            body: vec![IrStmt::Return(IrExpr::Record(rec))],
        };
        let payload_bytes = serde_json::to_vec(&big_payload).unwrap();
        use sha2::Digest;
        let mut hasher = sha2::Sha256::new();
        hasher.update(&payload_bytes);
        let payload_sha256 = hex::encode(hasher.finalize());

        let mut bundle = PatchBundle {
            bundle_version: 1,
            cell_id: "test.size_cap".into(),
            target_version: 1,
            parent_version: 0,
            spec_hash,
            kind: PatchKind::Implementation,
            target_kind: "cell".into(),
            isolation_tier: IsolationTier::Tier0,
            payload_sha256,
            payload: big_payload,
            attestation: Attestation {
                verifier_id: "test".into(),
                static_verified: true,
                taint_verified: true,
                smt_proved: true,
                smt_obligations: vec![],
                unit_tests_passed: 1,
                property_fuzz_cases: 0,
                genuine_replay_pass_rate_bps: 10000,
                adversarial_probes_contained: 0,
                issued_at_ms: 1,
            },
            key_id: String::new(),
            signature_hex: String::new(),
        };
        let msg = bundle.signing_bytes();
        bundle.signature_hex = hex::encode(sk.sign(&msg).to_bytes());

        let err = rt.stage_patch(bundle).unwrap_err();
        assert!(err.contains("PATCH_TOO_LARGE"), "expected PATCH_TOO_LARGE, got: {err}");
    }
}
