// The same C ABI harness is compiled as both ISO C11 and C++17.
#include "smart.h"
#include <stdio.h>
#include <string.h>
#include "text_check.h"
#ifdef __cplusplus
#include <memory>
#endif

int main(void) {
    static char line[262160];
    if (fgets(line, sizeof line, stdin) == NULL) return 1;
    line[strcspn(line, "\n")] = 0;
    SmartRuntimeHandle *h = smart_runtime_new(line);
    if (!h) return 2;
#ifdef __cplusplus
    std::unique_ptr<SmartRuntimeHandle, decltype(&smart_runtime_free)> holder(h, smart_runtime_free);
#endif
    size_t n = 0;
    const unsigned char *code = smart_text(&n);
    if (!code || !n) return 5;
    void *copy = malloc(n);
    if (!copy) return 6;
    memcpy(copy, code, n);
    while (fgets(line, sizeof line, stdin)) {
        char *arg = line + 2;
        char *reply;
        line[strcspn(line, "\n")] = 0;
        switch (line[0]) {
            case 'R': reply = smart_register_envelope(h, arg); break;
            case 'S': reply = smart_stage_patch(h, arg); break;
            case 'A': reply = smart_activate_patch(h, arg); break;
            case 'I': {
                char *split = strchr(arg, '\t');
                if (!split) return 3;
                *split = 0;
                reply = smart_invoke(h, arg, split+1, "{}");
                break;
            }
            default: return 4;
        }
        puts(reply);
        smart_free_str(reply);
    }
    size_t after = 0;
    if (smart_text(&after) != code || n != after || memcmp(copy, code, n)) return 7;
    free(copy);
    fprintf(stderr, "SMART executable bytes unchanged and R-X at both checks: %zu\n", n);
#ifndef __cplusplus
    smart_runtime_free(h);
#endif
    return 0;
}
