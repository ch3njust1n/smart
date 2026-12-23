#ifndef SMART_H
#define SMART_H

#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SmartRuntimeHandle SmartRuntimeHandle;
typedef char* (*SmartCapCallback)(void* user_data, const char* cap_name, const char* args_json);
typedef void (*SmartFreeCallback)(char* ptr);

SmartRuntimeHandle* smart_runtime_new(const char* pubkey_hex);
SmartRuntimeHandle* smart_runtime_new_with_root(
    const char* root_pubkey_hex,
    const char* initial_kid,
    const char* initial_verifier_hex
);
void smart_runtime_free(SmartRuntimeHandle* rt);

char* smart_register_envelope(SmartRuntimeHandle* rt, const char* envelope_json);
char* smart_seed_kv(SmartRuntimeHandle* rt, const char* kv_json);
void smart_set_cap_callback(
    SmartRuntimeHandle* rt,
    SmartCapCallback cb,
    SmartFreeCallback free_fn,
    void* user_data
);

char* smart_apply_key_manifest(SmartRuntimeHandle* rt, const char* manifest_json);
char* smart_rotate_secret(SmartRuntimeHandle* rt, const char* rotation_json);
char* smart_stage_patch(SmartRuntimeHandle* rt, const char* bundle_json);
char* smart_activate_patch(SmartRuntimeHandle* rt, const char* activate_json);
char* smart_activate_patch_set(SmartRuntimeHandle* rt, const char* specs_array_json);
char* smart_rollback(SmartRuntimeHandle* rt, const char* cell_id, int64_t target_version);
char* smart_probe_exec(SmartRuntimeHandle* rt, const char* cell_id, uint64_t version, const char* input_json);
char* smart_invoke(SmartRuntimeHandle* rt, const char* cell_id, const char* input_json, const char* ctx_json);
char* smart_drain_events(SmartRuntimeHandle* rt);
char* smart_cell_statuses(SmartRuntimeHandle* rt);
char* smart_world_summary(SmartRuntimeHandle* rt);
char* smart_causal_history(SmartRuntimeHandle* rt);
char* smart_export_snapshot(SmartRuntimeHandle* rt);
char* smart_import_snapshot(SmartRuntimeHandle* rt, const char* snapshot_json);
void smart_free_str(char* s);

#ifdef __cplusplus
}
#endif

#endif /* SMART_H */
