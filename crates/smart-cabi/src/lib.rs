use smart_ir::{ContractEnvelope, KeyManifest, PatchBundle, SecretRotationBundle};
use smart_vm::{
    ActivateSpec, HostCapProvider, InMemoryCapProvider, InvokeContext, RuntimeSnapshot,
    SmartRuntime,
};
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::Arc;

pub type SmartCapCallback =
    extern "C" fn(user_data: *mut c_void, cap_name: *const c_char, args_json: *const c_char) -> *mut c_char;
pub type SmartFreeCallback = extern "C" fn(ptr: *mut c_char);

struct CCallbackProvider {
    cb: SmartCapCallback,
    free_fn: Option<SmartFreeCallback>,
    user_data: usize,
}

unsafe impl Send for CCallbackProvider {}
unsafe impl Sync for CCallbackProvider {}

impl HostCapProvider for CCallbackProvider {
    fn call(&self, cap_name: &str, args: &[serde_json::Value]) -> Result<serde_json::Value, String> {
        let c_name = CString::new(cap_name).map_err(|e| e.to_string())?;
        let args_str = serde_json::to_string(args).map_err(|e| e.to_string())?;
        let c_args = CString::new(args_str).map_err(|e| e.to_string())?;
        let res_ptr = (self.cb)(self.user_data as *mut c_void, c_name.as_ptr(), c_args.as_ptr());
        if res_ptr.is_null() {
            return Err(format!("Host capability `{cap_name}` returned NULL"));
        }
        let s = unsafe { CStr::from_ptr(res_ptr).to_string_lossy().into_owned() };
        if let Some(free) = self.free_fn {
            free(res_ptr);
        }
        serde_json::from_str(&s).map_err(|e| format!("Invalid JSON from host cap `{cap_name}`: {e}"))
    }
}

pub struct SmartRuntimeHandle {
    rt: SmartRuntime,
    kv: Arc<InMemoryCapProvider>,
}

fn cstr_to_str<'a>(ptr: *const c_char) -> Result<&'a str, String> {
    if ptr.is_null() {
        return Err("NULL pointer argument".into());
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map_err(|e| format!("Invalid UTF-8: {e}"))
}

fn to_c_string(v: serde_json::Value) -> *mut c_char {
    let s = serde_json::to_string(&v).unwrap_or_else(|_| "{\"ok\":false,\"error\":\"serialize\"}".into());
    CString::new(s)
        .unwrap_or_else(|_| CString::new("{\"ok\":false,\"error\":\"nul\"}").unwrap())
        .into_raw()
}

fn ok_json(mut map: serde_json::Map<String, serde_json::Value>) -> *mut c_char {
    map.insert("ok".into(), serde_json::Value::Bool(true));
    to_c_string(serde_json::Value::Object(map))
}

fn err_json(msg: impl Into<String>) -> *mut c_char {
    to_c_string(serde_json::json!({ "ok": false, "error": msg.into() }))
}

#[no_mangle]
pub extern "C" fn smart_runtime_new(pubkey_hex: *const c_char) -> *mut SmartRuntimeHandle {
    let hex = match cstr_to_str(pubkey_hex) {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };
    let rt = match SmartRuntime::new(hex) {
        Ok(r) => r,
        Err(_) => return std::ptr::null_mut(),
    };
    let kv = Arc::new(InMemoryCapProvider::new());
    rt.set_cap_provider(kv.clone());
    Box::into_raw(Box::new(SmartRuntimeHandle { rt, kv }))
}

#[no_mangle]
pub extern "C" fn smart_runtime_new_with_root(
    root_pubkey_hex: *const c_char,
    initial_kid: *const c_char,
    initial_verifier_hex: *const c_char,
) -> *mut SmartRuntimeHandle {
    let rhex = match cstr_to_str(root_pubkey_hex) { Ok(s) => s, Err(_) => return std::ptr::null_mut() };
    let kid = match cstr_to_str(initial_kid) { Ok(s) => s, Err(_) => return std::ptr::null_mut() };
    let vhex = match cstr_to_str(initial_verifier_hex) { Ok(s) => s, Err(_) => return std::ptr::null_mut() };
    let rt = match SmartRuntime::new_with_root(rhex, kid, vhex) {
        Ok(r) => r,
        Err(_) => return std::ptr::null_mut(),
    };
    let kv = Arc::new(InMemoryCapProvider::new());
    rt.set_cap_provider(kv.clone());
    Box::into_raw(Box::new(SmartRuntimeHandle { rt, kv }))
}

#[no_mangle]
pub extern "C" fn smart_runtime_free(handle: *mut SmartRuntimeHandle) {
    if !handle.is_null() {
        unsafe { drop(Box::from_raw(handle)); }
    }
}

#[no_mangle]
pub extern "C" fn smart_register_envelope(handle: *mut SmartRuntimeHandle, envelope_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let s = match cstr_to_str(envelope_json) { Ok(s) => s, Err(e) => return err_json(e) };
    let env: ContractEnvelope = match serde_json::from_str(s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid envelope JSON: {e}")) };
    match h.rt.register_envelope(env) {
        Ok(spec_hash) => {
            let mut m = serde_json::Map::new();
            m.insert("spec_hash".into(), serde_json::json!(spec_hash));
            ok_json(m)
        }
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_seed_kv(handle: *mut SmartRuntimeHandle, kv_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let s = match cstr_to_str(kv_json) { Ok(s) => s, Err(e) => return err_json(e) };
    let map: HashMap<String, serde_json::Value> = match serde_json::from_str(s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid KV JSON: {e}")) };
    h.kv.seed_kv(&map);
    ok_json(serde_json::Map::new())
}

#[no_mangle]
pub extern "C" fn smart_set_cap_callback(
    handle: *mut SmartRuntimeHandle,
    cb: SmartCapCallback,
    free_fn: Option<SmartFreeCallback>,
    user_data: *mut c_void,
) {
    if let Some(h) = unsafe { handle.as_ref() } {
        h.rt.set_cap_provider(Arc::new(CCallbackProvider { cb, free_fn, user_data: user_data as usize }));
    }
}

#[no_mangle]
pub extern "C" fn smart_apply_key_manifest(handle: *mut SmartRuntimeHandle, manifest_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let s = match cstr_to_str(manifest_json) { Ok(s) => s, Err(e) => return err_json(e) };
    let manifest: KeyManifest = match serde_json::from_str(s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid KeyManifest JSON: {e}")) };
    match h.rt.apply_key_manifest(manifest) {
        Ok(ver) => {
            let mut m = serde_json::Map::new();
            m.insert("manifest_version".into(), serde_json::json!(ver));
            ok_json(m)
        }
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_rotate_secret(handle: *mut SmartRuntimeHandle, rotation_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let s = match cstr_to_str(rotation_json) { Ok(s) => s, Err(e) => return err_json(e) };
    let rot: SecretRotationBundle = match serde_json::from_str(s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid SecretRotationBundle JSON: {e}")) };
    match h.rt.rotate_secret(rot) {
        Ok(ver) => {
            let mut m = serde_json::Map::new();
            m.insert("rotation_version".into(), serde_json::json!(ver));
            ok_json(m)
        }
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_stage_patch(handle: *mut SmartRuntimeHandle, bundle_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let s = match cstr_to_str(bundle_json) { Ok(s) => s, Err(e) => return err_json(e) };
    if s.len() > smart_ir::MAX_WIRE_BUNDLE_BYTES {
        return err_json(format!("PATCH_TOO_LARGE: wire bundle {} bytes exceeds pre-parse limit {}", s.len(), smart_ir::MAX_WIRE_BUNDLE_BYTES));
    }
    let bundle: PatchBundle = match serde_json::from_str(s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid PatchBundle JSON: {e}")) };
    match h.rt.stage_patch(bundle) {
        Ok(ver) => {
            let mut m = serde_json::Map::new();
            m.insert("version".into(), serde_json::json!(ver));
            ok_json(m)
        }
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_activate_patch(handle: *mut SmartRuntimeHandle, activate_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let s = match cstr_to_str(activate_json) { Ok(s) => s, Err(e) => return err_json(e) };
    let spec: ActivateSpec = match serde_json::from_str(s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid ActivateSpec JSON: {e}")) };
    match h.rt.activate_patch(spec) {
        Ok(()) => ok_json(serde_json::Map::new()),
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_activate_patch_set(handle: *mut SmartRuntimeHandle, specs_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let s = match cstr_to_str(specs_json) { Ok(s) => s, Err(e) => return err_json(e) };
    let specs: Vec<ActivateSpec> = match serde_json::from_str(s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid ActivateSpec[] JSON: {e}")) };
    match h.rt.activate_patch_set(specs) {
        Ok(world_hash) => {
            let mut m = serde_json::Map::new();
            m.insert("world_hash".into(), serde_json::json!(world_hash));
            ok_json(m)
        }
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_rollback(handle: *mut SmartRuntimeHandle, cell_id: *const c_char, target_version: i64) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let cid = match cstr_to_str(cell_id) { Ok(s) => s, Err(e) => return err_json(e) };
    let ver_opt = if target_version > 0 { Some(target_version as u64) } else { None };
    match h.rt.rollback(cid, ver_opt) {
        Ok(v) => {
            let mut m = serde_json::Map::new();
            m.insert("active_version".into(), serde_json::json!(v));
            ok_json(m)
        }
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_probe_exec(handle: *mut SmartRuntimeHandle, cell_id: *const c_char, version: u64, input_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let cid = match cstr_to_str(cell_id) { Ok(s) => s, Err(e) => return err_json(e) };
    let inp_s = match cstr_to_str(input_json) { Ok(s) => s, Err(e) => return err_json(e) };
    let inp: serde_json::Value = match serde_json::from_str(inp_s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid input JSON: {e}")) };
    match h.rt.probe_exec(cid, version, &inp) {
        Ok(res) => {
            let mut m = serde_json::Map::new();
            m.insert("result".into(), serde_json::to_value(res).unwrap());
            ok_json(m)
        }
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_invoke(handle: *mut SmartRuntimeHandle, cell_id: *const c_char, input_json: *const c_char, ctx_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let cid = match cstr_to_str(cell_id) { Ok(s) => s, Err(e) => return err_json(e) };
    let inp_s = match cstr_to_str(input_json) { Ok(s) => s, Err(e) => return err_json(e) };
    let inp: serde_json::Value = match serde_json::from_str(inp_s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid input JSON: {e}")) };
    let ctx: InvokeContext = if ctx_json.is_null() {
        InvokeContext::default()
    } else {
        match cstr_to_str(ctx_json).and_then(|s| {
            if s.trim().is_empty() { Ok(InvokeContext::default()) } else { serde_json::from_str(s).map_err(|e| e.to_string()) }
        }) {
            Ok(c) => c,
            Err(e) => return err_json(format!("Invalid ctx JSON: {e}")),
        }
    };
    match h.rt.invoke(cid, &inp, &ctx) {
        Ok(res) => {
            let mut m = serde_json::Map::new();
            m.insert("result".into(), serde_json::to_value(res).unwrap());
            ok_json(m)
        }
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_drain_events(handle: *mut SmartRuntimeHandle) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let mut m = serde_json::Map::new();
    m.insert("events".into(), serde_json::to_value(h.rt.drain_events()).unwrap());
    ok_json(m)
}

#[no_mangle]
pub extern "C" fn smart_cell_statuses(handle: *mut SmartRuntimeHandle) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let mut m = serde_json::Map::new();
    m.insert("cells".into(), serde_json::to_value(h.rt.cell_statuses()).unwrap());
    ok_json(m)
}

#[no_mangle]
pub extern "C" fn smart_world_summary(handle: *mut SmartRuntimeHandle) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let mut m = serde_json::Map::new();
    m.insert("world".into(), serde_json::to_value(h.rt.world_summary()).unwrap());
    ok_json(m)
}

#[no_mangle]
pub extern "C" fn smart_causal_history(handle: *mut SmartRuntimeHandle) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let mut m = serde_json::Map::new();
    m.insert("history".into(), serde_json::to_value(h.rt.causal_history()).unwrap());
    ok_json(m)
}

#[no_mangle]
pub extern "C" fn smart_export_snapshot(handle: *mut SmartRuntimeHandle) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let mut m = serde_json::Map::new();
    m.insert("snapshot".into(), serde_json::to_value(h.rt.export_snapshot()).unwrap());
    ok_json(m)
}

#[no_mangle]
pub extern "C" fn smart_import_snapshot(handle: *mut SmartRuntimeHandle, snapshot_json: *const c_char) -> *mut c_char {
    let Some(h) = (unsafe { handle.as_ref() }) else { return err_json("NULL handle"); };
    let s = match cstr_to_str(snapshot_json) { Ok(s) => s, Err(e) => return err_json(e) };
    let snap: RuntimeSnapshot = match serde_json::from_str(s) { Ok(v) => v, Err(e) => return err_json(format!("Invalid snapshot JSON: {e}")) };
    match h.rt.import_snapshot(snap) {
        Ok(()) => ok_json(serde_json::Map::new()),
        Err(e) => err_json(e),
    }
}

#[no_mangle]
pub extern "C" fn smart_free_str(s: *mut c_char) {
    if !s.is_null() {
        unsafe { drop(CString::from_raw(s)); }
    }
}
