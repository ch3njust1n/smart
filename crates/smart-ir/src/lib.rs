use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum IsolationTier {
    Tier0 = 0,
    Tier1 = 1,
    Tier2 = 2,
    Tier3 = 3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Taint {
    Clean,
    Tainted(String),
}

impl Taint {
    pub fn is_tainted(&self) -> bool {
        matches!(self, Taint::Tainted(_))
    }

    pub fn join(&self, other: &Taint) -> Taint {
        match (self, other) {
            (Taint::Tainted(a), _) => Taint::Tainted(a.clone()),
            (_, Taint::Tainted(b)) => Taint::Tainted(b.clone()),
            _ => Taint::Clean,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value")]
pub enum Val {
    Null,
    Int(i64),
    Bool(bool),
    Str(String),
    List(Vec<TaggedValue>),
    Record(BTreeMap<String, TaggedValue>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaggedValue {
    pub data: Val,
    pub taint: Taint,
}

impl TaggedValue {
    pub fn clean(data: Val) -> Self {
        Self {
            data,
            taint: Taint::Clean,
        }
    }

    pub fn tainted(data: Val, origin: impl Into<String>) -> Self {
        Self {
            data,
            taint: Taint::Tainted(origin.into()),
        }
    }

    pub fn to_plain_json(&self) -> serde_json::Value {
        val_to_json(&self.data)
    }
}

pub fn val_to_json(v: &Val) -> serde_json::Value {
    match v {
        Val::Null => serde_json::Value::Null,
        Val::Int(n) => serde_json::json!(n),
        Val::Bool(b) => serde_json::json!(b),
        Val::Str(s) => serde_json::json!(s),
        Val::List(items) => {
            serde_json::Value::Array(items.iter().map(|tv| val_to_json(&tv.data)).collect())
        }
        Val::Record(map) => {
            let mut out = serde_json::Map::new();
            for (k, tv) in map {
                out.insert(k.clone(), val_to_json(&tv.data));
            }
            serde_json::Value::Object(out)
        }
    }
}

pub fn json_to_val(v: &serde_json::Value, taint: Taint) -> Result<TaggedValue, String> {
    let data = match v {
        serde_json::Value::Null => Val::Null,
        serde_json::Value::Bool(b) => Val::Bool(*b),
        serde_json::Value::Number(n) => {
            let i = n.as_i64().ok_or_else(|| {
                format!("Only 64-bit integer numbers are supported in SMART-IR v1, got {n}")
            })?;
            Val::Int(i)
        }
        serde_json::Value::String(s) => Val::Str(s.clone()),
        serde_json::Value::Array(arr) => {
            let mut items = Vec::with_capacity(arr.len());
            for item in arr {
                items.push(json_to_val(item, taint.clone())?);
            }
            Val::List(items)
        }
        serde_json::Value::Object(map) => {
            let mut rec = BTreeMap::new();
            for (k, val) in map {
                rec.insert(k.clone(), json_to_val(val, taint.clone())?);
            }
            Val::Record(rec)
        }
    };
    Ok(TaggedValue { data, taint })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldSpec {
    pub ty: String,
    pub optional: bool,
    pub tainted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapGrant {
    pub name: String,
    pub arg_prefix: Option<String>,
    pub require_clean: bool,
    pub mutating: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectGrant {
    pub name: String,
    #[serde(default)]
    pub irreversible: bool,
    /// List of field names that MUST be Clean (or ["*"] to require all fields Clean).
    #[serde(default)]
    pub require_clean_fields: Vec<String>,
}

pub const DEFAULT_MAX_PATCH_BYTES: usize = 65_536;
pub const MAX_WIRE_BUNDLE_BYTES: usize = 262_144;

pub fn default_max_patch_bytes() -> usize {
    DEFAULT_MAX_PATCH_BYTES
}

fn is_default_max_patch_bytes(v: &usize) -> bool {
    *v == DEFAULT_MAX_PATCH_BYTES
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceBudget {
    pub fuel: u64,
    pub max_mem_bytes: usize,
    pub max_host_calls: u32,
    #[serde(default = "default_max_patch_bytes", skip_serializing_if = "is_default_max_patch_bytes")]
    pub max_patch_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContractEnvelope {
    pub cell_id: String,
    pub input_fields: BTreeMap<String, FieldSpec>,
    pub output_fields: BTreeMap<String, FieldSpec>,
    pub caps: Vec<CapGrant>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<EffectGrant>,
    pub budget: ResourceBudget,
    pub min_tier: IsolationTier,
    pub requires: Vec<IrExpr>,
    pub ensures: Vec<IrExpr>,
    pub signals: BTreeMap<String, BTreeMap<String, String>>,
    pub fallback: BTreeMap<String, Val>,
}

impl ContractEnvelope {
    pub fn spec_hash(&self) -> String {
        let canonical = serde_json::to_vec(self).expect("canonical envelope serialize");
        let mut hasher = Sha256::new();
        hasher.update(&canonical);
        format!("sha256:{}", hex::encode(hasher.finalize()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Concat,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuiltinFn {
    Clamp,
    Min,
    Max,
    Len,
    ByteLen,
    IsAscii,
    SanitizeAlnum,
    SanitizeUrl,
    StartsWith,
    Contains,
    Classify,
    IsSome,
    UnwrapOr,
    CryptoSign,
    CryptoVerify,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchPat {
    Int(i64),
    Bool(bool),
    Str(String),
    Null,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IrExpr {
    LitInt(i64),
    LitBool(bool),
    LitStr(String),
    LitNull,
    Var(String),
    Field {
        target: Box<IrExpr>,
        field: String,
    },
    List(Vec<IrExpr>),
    Record(BTreeMap<String, IrExpr>),
    Unary {
        op: UnaryOp,
        expr: Box<IrExpr>,
    },
    Binary {
        op: BinaryOp,
        lhs: Box<IrExpr>,
        rhs: Box<IrExpr>,
    },
    CallBuiltin {
        func: BuiltinFn,
        args: Vec<IrExpr>,
    },
    CallCap {
        cap: String,
        args: Vec<IrExpr>,
    },
    StateGet(String),
    MatchExpr {
        scrutinee: Box<IrExpr>,
        arms: Vec<(MatchPat, Vec<IrStmt>, IrExpr)>,
        default: Option<(Vec<IrStmt>, Box<IrExpr>)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum IrStmt {
    Let {
        name: String,
        require_clean: bool,
        expr: IrExpr,
    },
    Assign {
        name: String,
        expr: IrExpr,
    },
    If {
        cond: IrExpr,
        then_body: Vec<IrStmt>,
        else_body: Vec<IrStmt>,
    },
    ForLimit {
        var: String,
        start: IrExpr,
        end: IrExpr,
        limit: u64,
        body: Vec<IrStmt>,
    },
    StateSet {
        key: String,
        expr: IrExpr,
    },
    EmitSignal {
        name: String,
        fields: BTreeMap<String, IrExpr>,
    },
    EmitEffect {
        name: String,
        irreversible: bool,
        fields: BTreeMap<String, IrExpr>,
    },
    TightenBudget {
        fuel: Option<u64>,
        max_host_calls: Option<u32>,
    },
    Reject {
        code: String,
    },
    Return(IrExpr),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IrProgram {
    pub cell_id: String,
    pub version: u64,
    pub kind: PatchKind,
    pub body: Vec<IrStmt>,
}

impl IrProgram {
    pub fn sha256_hex(&self) -> String {
        let canonical = serde_json::to_vec(self).expect("canonical IrProgram serialize");
        let mut hasher = Sha256::new();
        hasher.update(&canonical);
        format!("sha256:{}", hex::encode(hasher.finalize()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PatchKind {
    Implementation,
    DefensiveGuard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attestation {
    pub verifier_id: String,
    pub static_verified: bool,
    pub taint_verified: bool,
    pub smt_proved: bool,
    pub smt_obligations: Vec<String>,
    pub unit_tests_passed: u32,
    pub property_fuzz_cases: u32,
    pub genuine_replay_pass_rate_bps: u32,
    pub adversarial_probes_contained: u32,
    pub issued_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchBundle {
    pub bundle_version: u32,
    pub cell_id: String,
    pub target_version: u64,
    pub parent_version: u64,
    pub spec_hash: String,
    pub kind: PatchKind,
    pub target_kind: String,
    pub isolation_tier: IsolationTier,
    pub payload_sha256: String,
    pub payload: IrProgram,
    pub attestation: Attestation,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key_id: String,
    pub signature_hex: String,
}

#[derive(Serialize)]
struct CanonicalSigningView<'a> {
    bundle_version: u32,
    cell_id: &'a str,
    target_version: u64,
    parent_version: u64,
    spec_hash: &'a str,
    kind: PatchKind,
    target_kind: &'a str,
    isolation_tier: IsolationTier,
    payload_sha256: &'a str,
    attestation: &'a Attestation,
}

#[derive(Serialize)]
struct CanonicalSigningViewV2<'a> {
    bundle_version: u32,
    cell_id: &'a str,
    target_version: u64,
    parent_version: u64,
    spec_hash: &'a str,
    kind: PatchKind,
    target_kind: &'a str,
    isolation_tier: IsolationTier,
    payload_sha256: &'a str,
    attestation: &'a Attestation,
    key_id: &'a str,
}

impl PatchBundle {
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = b"SMART-PATCH-V1\n".to_vec();
        if self.key_id.is_empty() {
            let view = CanonicalSigningView {
                bundle_version: self.bundle_version,
                cell_id: &self.cell_id,
                target_version: self.target_version,
                parent_version: self.parent_version,
                spec_hash: &self.spec_hash,
                kind: self.kind,
                target_kind: &self.target_kind,
                isolation_tier: self.isolation_tier,
                payload_sha256: &self.payload_sha256,
                attestation: &self.attestation,
            };
            out.extend_from_slice(&serde_json::to_vec(&view).expect("signing view serialize"));
        } else {
            let view = CanonicalSigningViewV2 {
                bundle_version: self.bundle_version,
                cell_id: &self.cell_id,
                target_version: self.target_version,
                parent_version: self.parent_version,
                spec_hash: &self.spec_hash,
                kind: self.kind,
                target_kind: &self.target_kind,
                isolation_tier: self.isolation_tier,
                payload_sha256: &self.payload_sha256,
                attestation: &self.attestation,
                key_id: &self.key_id,
            };
            out.extend_from_slice(&serde_json::to_vec(&view).expect("signing view v2 serialize"));
        }
        out
    }
}

/// 2-Tier TUF KeyManifest signed by the offline Root Key for zero-downtime key rotation & revocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifierKeyEntry {
    pub key_id: String,
    pub pubkey_hex: String,
    pub revoked: bool,
    pub not_after_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyManifest {
    pub manifest_version: u64,
    pub keys: Vec<VerifierKeyEntry>,
    pub issued_at_ms: u64,
    pub root_signature_hex: String,
}

#[derive(Serialize)]
struct KeyManifestSigningView<'a> {
    manifest_version: u64,
    keys: &'a [VerifierKeyEntry],
    issued_at_ms: u64,
}

impl KeyManifest {
    pub fn signing_bytes(&self) -> Vec<u8> {
        let view = KeyManifestSigningView {
            manifest_version: self.manifest_version,
            keys: &self.keys,
            issued_at_ms: self.issued_at_ms,
        };
        let mut out = b"SMART-KEY-MANIFEST-V1\n".to_vec();
        out.extend_from_slice(&serde_json::to_vec(&view).expect("key manifest serialize"));
        out
    }
}

/// Signed opaque secret rotation frame (secrets live strictly inside the Kernel Boundary;
/// mutable code invokes handles like `crypto_sign("jwt.signing", msg)` and never sees raw bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRotationBundle {
    pub rotation_version: u64,
    pub handle_id: String,
    pub secret_id: String,
    pub secret_material_hex: String,
    pub retire_previous: bool,
    pub issued_at_ms: u64,
    pub root_signature_hex: String,
}

#[derive(Serialize)]
struct SecretRotationSigningView<'a> {
    rotation_version: u64,
    handle_id: &'a str,
    secret_id: &'a str,
    secret_material_hex: &'a str,
    retire_previous: bool,
    issued_at_ms: u64,
}

impl SecretRotationBundle {
    pub fn signing_bytes(&self) -> Vec<u8> {
        let view = SecretRotationSigningView {
            rotation_version: self.rotation_version,
            handle_id: &self.handle_id,
            secret_id: &self.secret_id,
            secret_material_hex: &self.secret_material_hex,
            retire_previous: self.retire_previous,
            issued_at_ms: self.issued_at_ms,
        };
        let mut out = b"SMART-SECRET-ROTATE-V1\n".to_vec();
        out.extend_from_slice(&serde_json::to_vec(&view).expect("secret rotate serialize"));
        out
    }
}

/// Pure, inspectable EffectIntent emitted by a strand and arbitrated at The Effect Boundary (B).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectIntent {
    pub cell_id: String,
    pub version: u64,
    pub effect_name: String,
    pub irreversible: bool,
    pub fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for VerifyError {}

const MAX_STATIC_LOOP_LIMIT: u64 = 100_000;

/// Fast (<1ms) static verifier executed both in Control Plane and locally in every Edge/Server Kernel.
pub fn verify_program_against_envelope(
    envelope: &ContractEnvelope,
    program: &IrProgram,
) -> Result<(), VerifyError> {
    if program.cell_id != envelope.cell_id {
        return Err(VerifyError {
            code: "CELL_ID_MISMATCH".into(),
            message: format!(
                "Program cell_id `{}` does not match envelope `{}`",
                program.cell_id, envelope.cell_id
            ),
        });
    }

    let mut taint_env: HashMap<String, bool> = HashMap::new();
    let mut has_return = false;
    verify_stmts(
        envelope,
        program.kind,
        &program.body,
        &mut taint_env,
        &mut has_return,
    )?;

    if program.kind == PatchKind::Implementation && !has_return {
        return Err(VerifyError {
            code: "MISSING_RETURN".into(),
            message: "Implementation cell must contain a return statement".into(),
        });
    }

    Ok(())
}

pub fn verify_bundle_static(
    envelope: &ContractEnvelope,
    bundle: &PatchBundle,
) -> Result<(), VerifyError> {
    if bundle.bundle_version != 1 {
        return Err(VerifyError {
            code: "UNSUPPORTED_BUNDLE_VERSION".into(),
            message: format!("Unsupported bundle_version {}", bundle.bundle_version),
        });
    }
    if bundle.cell_id != envelope.cell_id {
        return Err(VerifyError {
            code: "CELL_ID_MISMATCH".into(),
            message: format!(
                "Bundle cell_id `{}` != envelope `{}`",
                bundle.cell_id, envelope.cell_id
            ),
        });
    }
    let expected_spec = envelope.spec_hash();
    if bundle.spec_hash != expected_spec {
        return Err(VerifyError {
            code: "SPEC_HASH_MISMATCH".into(),
            message: format!(
                "Bundle spec_hash `{}` != pinned envelope `{}`",
                bundle.spec_hash, expected_spec
            ),
        });
    }
    if bundle.isolation_tier > envelope.min_tier {
        return Err(VerifyError {
            code: "ISOLATION_TIER_DOWNGRADE".into(),
            message: format!(
                "Bundle tier {:?} is weaker than envelope min_tier {:?}",
                bundle.isolation_tier, envelope.min_tier
            ),
        });
    }
    if bundle.target_kind != "smart-ir-v1" {
        return Err(VerifyError {
            code: "UNSUPPORTED_TARGET_KIND".into(),
            message: format!("Unsupported target_kind `{}`", bundle.target_kind),
        });
    }
    if bundle.kind != bundle.payload.kind {
        return Err(VerifyError {
            code: "PATCH_KIND_MISMATCH".into(),
            message: "Bundle kind does not match IR program kind".into(),
        });
    }
    let att = &bundle.attestation;
    let needs_proof = bundle.kind == PatchKind::Implementation && !envelope.ensures.is_empty();
    if !att.static_verified
        || !att.taint_verified
        || (needs_proof && (!att.smt_proved || att.smt_obligations.is_empty()))
    {
        return Err(VerifyError {
            code: "MISSING_ATTESTATION".into(),
            message: "Required verification evidence is missing".into(),
        });
    }
    let computed_sha = bundle.payload.sha256_hex();
    if bundle.payload_sha256 != computed_sha {
        return Err(VerifyError {
            code: "PAYLOAD_HASH_MISMATCH".into(),
            message: format!(
                "Bundle payload_sha256 `{}` != computed `{}`",
                bundle.payload_sha256, computed_sha
            ),
        });
    }

    verify_program_against_envelope(envelope, &bundle.payload)
}

fn verify_stmts(
    envelope: &ContractEnvelope,
    kind: PatchKind,
    stmts: &[IrStmt],
    taint_env: &mut HashMap<String, bool>,
    has_return: &mut bool,
) -> Result<(), VerifyError> {
    for stmt in stmts {
        match stmt {
            IrStmt::Let {
                name,
                require_clean,
                expr,
            } => {
                let is_tainted = verify_expr(envelope, kind, expr, taint_env)?;
                if *require_clean && is_tainted {
                    return Err(VerifyError {
                        code: "TAINT_TYPE_VIOLATION".into(),
                        message: format!(
                            "Variable `{name}` declared Clean<T> cannot be assigned tainted expression"
                        ),
                    });
                }
                taint_env.insert(name.clone(), is_tainted);
            }
            IrStmt::Assign { name, expr } => {
                let is_tainted = verify_expr(envelope, kind, expr, taint_env)?;
                taint_env.insert(name.clone(), is_tainted);
            }
            IrStmt::If {
                cond,
                then_body,
                else_body,
            } => {
                verify_expr(envelope, kind, cond, taint_env)?;
                let mut then_env = taint_env.clone();
                let mut else_env = taint_env.clone();
                let mut ret_then = false;
                let mut ret_else = false;
                verify_stmts(envelope, kind, then_body, &mut then_env, &mut ret_then)?;
                verify_stmts(envelope, kind, else_body, &mut else_env, &mut ret_else)?;
                for (k, v) in then_env {
                    let existing = taint_env.get(&k).copied().unwrap_or(false);
                    taint_env.insert(k, existing || v);
                }
                for (k, v) in else_env {
                    let existing = taint_env.get(&k).copied().unwrap_or(false);
                    taint_env.insert(k, existing || v);
                }
                if ret_then && ret_else {
                    *has_return = true;
                }
            }
            IrStmt::ForLimit {
                var,
                start,
                end,
                limit,
                body,
            } => {
                if *limit == 0 || *limit > MAX_STATIC_LOOP_LIMIT {
                    return Err(VerifyError {
                        code: "INVALID_LOOP_LIMIT".into(),
                        message: format!(
                            "Loop limit {limit} out of allowed bounds 1..={MAX_STATIC_LOOP_LIMIT}"
                        ),
                    });
                }
                let t1 = verify_expr(envelope, kind, start, taint_env)?;
                let t2 = verify_expr(envelope, kind, end, taint_env)?;
                let mut loop_env = taint_env.clone();
                loop_env.insert(var.clone(), t1 || t2);
                let mut loop_ret = false;
                verify_stmts(envelope, kind, body, &mut loop_env, &mut loop_ret)?;
                for (k, v) in loop_env {
                    if taint_env.contains_key(&k) {
                        let existing = taint_env[&k];
                        taint_env.insert(k, existing || v);
                    }
                }
            }
            IrStmt::StateSet { key: _, expr } => {
                if kind == PatchKind::DefensiveGuard {
                    return Err(VerifyError {
                        code: "GUARD_NOT_PURE".into(),
                        message: "DefensiveGuard cannot mutate state via state.set".into(),
                    });
                }
                verify_expr(envelope, kind, expr, taint_env)?;
            }
            IrStmt::EmitSignal { name, fields } => {
                let schema = envelope.signals.get(name).ok_or_else(|| VerifyError {
                    code: "UNDECLARED_SIGNAL".into(),
                    message: format!("Signal `{name}` is not declared in envelope.signals"),
                })?;
                for (fname, fexpr) in fields {
                    if !schema.contains_key(fname) {
                        return Err(VerifyError {
                            code: "UNDECLARED_SIGNAL_FIELD".into(),
                            message: format!("Field `{fname}` is not declared in signal `{name}`"),
                        });
                    }
                    let tainted = verify_expr(envelope, kind, fexpr, taint_env)?;
                    if tainted {
                        return Err(VerifyError {
                            code: "TAINTED_SIGNAL_LEAK".into(),
                            message: format!(
                                "Signal `{name}.{fname}` cannot receive Tainted data (anti-prompt-injection invariant)"
                            ),
                        });
                    }
                }
            }
            IrStmt::EmitEffect {
                name,
                irreversible,
                fields,
            } => {
                if kind == PatchKind::DefensiveGuard {
                    return Err(VerifyError {
                        code: "GUARD_NOT_PURE".into(),
                        message: format!("DefensiveGuard cannot emit external effect `{name}`"),
                    });
                }
                let grant = envelope
                    .effects
                    .iter()
                    .find(|g| g.name == *name)
                    .ok_or_else(|| VerifyError {
                        code: "EFFECT_DENIED".into(),
                        message: format!("Effect `{name}` is not granted in envelope.effects"),
                    })?;
                if grant.irreversible && !*irreversible {
                    return Err(VerifyError {
                        code: "EFFECT_IRREVERSIBILITY_MISMATCH".into(),
                        message: format!(
                            "Effect `{name}` is declared irreversible in envelope and must be emitted with `irreversible effect`"
                        ),
                    });
                }
                let all_clean = grant.require_clean_fields.iter().any(|f| f == "*");
                for (fname, fexpr) in fields {
                    let tainted = verify_expr(envelope, kind, fexpr, taint_env)?;
                    let needs_clean =
                        all_clean || grant.require_clean_fields.iter().any(|f| f == fname);
                    if needs_clean && tainted {
                        return Err(VerifyError {
                            code: "TAINTED_EFFECT_ARG".into(),
                            message: format!(
                                "Effect `{name}.{fname}` requires Clean data (blocks XSS / injection)"
                            ),
                        });
                    }
                }
            }
            IrStmt::TightenBudget {
                fuel,
                max_host_calls,
            } => {
                if kind != PatchKind::DefensiveGuard {
                    return Err(VerifyError {
                        code: "TIGHTEN_BUDGET_ONLY_IN_GUARD".into(),
                        message: "tighten_budget is only permitted inside DefensiveGuard".into(),
                    });
                }
                if let Some(f) = fuel {
                    if *f > envelope.budget.fuel {
                        return Err(VerifyError {
                            code: "GUARD_NOT_MONOTONIC".into(),
                            message: format!(
                                "Guard fuel {f} exceeds envelope budget {}",
                                envelope.budget.fuel
                            ),
                        });
                    }
                }
                if let Some(h) = max_host_calls {
                    if *h > envelope.budget.max_host_calls {
                        return Err(VerifyError {
                            code: "GUARD_NOT_MONOTONIC".into(),
                            message: format!(
                                "Guard max_host_calls {h} exceeds envelope budget {}",
                                envelope.budget.max_host_calls
                            ),
                        });
                    }
                }
            }
            IrStmt::Reject { code } => {
                if code.is_empty() {
                    return Err(VerifyError {
                        code: "EMPTY_REJECT_CODE".into(),
                        message: "reject error code cannot be empty".into(),
                    });
                }
            }
            IrStmt::Return(expr) => {
                if kind == PatchKind::DefensiveGuard {
                    return Err(VerifyError {
                        code: "GUARD_CANNOT_RETURN_OUTPUT".into(),
                        message: "DefensiveGuard cannot return output directly; use reject or fallthrough".into(),
                    });
                }
                verify_expr(envelope, kind, expr, taint_env)?;
                *has_return = true;
            }
        }
    }
    Ok(())
}

fn verify_expr(
    envelope: &ContractEnvelope,
    kind: PatchKind,
    expr: &IrExpr,
    taint_env: &HashMap<String, bool>,
) -> Result<bool, VerifyError> {
    match expr {
        IrExpr::LitInt(_) | IrExpr::LitBool(_) | IrExpr::LitStr(_) | IrExpr::LitNull => Ok(false),
        IrExpr::Var(name) => {
            if name == "in" || name == "out" {
                Ok(false)
            } else {
                Ok(taint_env.get(name).copied().unwrap_or(false))
            }
        }
        IrExpr::Field { target, field } => {
            if let IrExpr::Var(root) = target.as_ref() {
                if root == "in" {
                    let spec = envelope.input_fields.get(field).ok_or_else(|| VerifyError {
                        code: "UNKNOWN_INPUT_FIELD".into(),
                        message: format!("Input field `in.{field}` is not in envelope"),
                    })?;
                    return Ok(spec.tainted);
                }
            }
            verify_expr(envelope, kind, target, taint_env)
        }
        IrExpr::List(items) => {
            let mut any_tainted = false;
            for item in items {
                any_tainted |= verify_expr(envelope, kind, item, taint_env)?;
            }
            Ok(any_tainted)
        }
        IrExpr::Record(fields) => {
            let mut any_tainted = false;
            for expr in fields.values() {
                any_tainted |= verify_expr(envelope, kind, expr, taint_env)?;
            }
            Ok(any_tainted)
        }
        IrExpr::Unary { expr, .. } => verify_expr(envelope, kind, expr, taint_env),
        IrExpr::Binary { lhs, rhs, .. } => {
            let t1 = verify_expr(envelope, kind, lhs, taint_env)?;
            let t2 = verify_expr(envelope, kind, rhs, taint_env)?;
            Ok(t1 || t2)
        }
        IrExpr::CallBuiltin { func, args } => {
            let mut arg_taints = Vec::with_capacity(args.len());
            for a in args {
                arg_taints.push(verify_expr(envelope, kind, a, taint_env)?);
            }
            match func {
                BuiltinFn::SanitizeAlnum
                | BuiltinFn::SanitizeUrl
                | BuiltinFn::Len
                | BuiltinFn::ByteLen
                | BuiltinFn::IsAscii
                | BuiltinFn::Classify
                | BuiltinFn::IsSome
                | BuiltinFn::CryptoVerify => Ok(false),
                BuiltinFn::CryptoSign => {
                    if arg_taints.iter().any(|t| *t) {
                        return Err(VerifyError {
                            code: "TAINTED_CRYPTO_ARG".into(),
                            message: "crypto_sign requires Clean handle and Clean payload".into(),
                        });
                    }
                    Ok(false)
                }
                BuiltinFn::Clamp
                | BuiltinFn::Min
                | BuiltinFn::Max
                | BuiltinFn::StartsWith
                | BuiltinFn::Contains
                | BuiltinFn::UnwrapOr => Ok(arg_taints.into_iter().any(|t| t)),
            }
        }
        IrExpr::CallCap { cap, args } => {
            let grant = envelope
                .caps
                .iter()
                .find(|g| g.name == *cap)
                .ok_or_else(|| VerifyError {
                    code: "CAPABILITY_DENIED".into(),
                    message: format!("Capability `{cap}` is not granted in envelope.caps"),
                })?;
            if kind == PatchKind::DefensiveGuard && grant.mutating {
                return Err(VerifyError {
                    code: "GUARD_NOT_PURE".into(),
                    message: format!("DefensiveGuard cannot invoke mutating capability `{cap}`"),
                });
            }
            for (idx, a) in args.iter().enumerate() {
                let tainted = verify_expr(envelope, kind, a, taint_env)?;
                if grant.require_clean && tainted {
                    return Err(VerifyError {
                        code: "TAINTED_CAPABILITY_ARG".into(),
                        message: format!(
                            "Capability `{cap}` arg #{idx} received Tainted data without sanitization"
                        ),
                    });
                }
            }
            Ok(false)
        }
        IrExpr::StateGet(_) => Ok(false),
        IrExpr::MatchExpr {
            scrutinee,
            arms,
            default,
        } => {
            verify_expr(envelope, kind, scrutinee, taint_env)?;
            let mut out_tainted = false;
            for (_pat, stmts, val_expr) in arms {
                let mut env_copy = taint_env.clone();
                let mut dummy_ret = false;
                verify_stmts(envelope, kind, stmts, &mut env_copy, &mut dummy_ret)?;
                out_tainted |= verify_expr(envelope, kind, val_expr, &env_copy)?;
            }
            if let Some((stmts, val_expr)) = default {
                let mut env_copy = taint_env.clone();
                let mut dummy_ret = false;
                verify_stmts(envelope, kind, stmts, &mut env_copy, &mut dummy_ret)?;
                out_tainted |= verify_expr(envelope, kind, val_expr, &env_copy)?;
            }
            Ok(out_tainted)
        }
    }
}
