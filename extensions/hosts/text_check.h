// Inspect only this client's linked SMART code. Compare before and after, never write.
#include <stdint.h>
#include <stdlib.h>
#ifdef __APPLE__
#include <dlfcn.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <mach-o/getsect.h>
#endif

static const unsigned char *smart_text(size_t *n) {
#ifdef __APPLE__
    Dl_info image;
    if (!dladdr((const void *)smart_invoke, &image)) return NULL;
    unsigned long size = 0;
    const unsigned char *code = getsectiondata(
        (const struct mach_header_64 *)image.dli_fbase, "__TEXT", "__text", &size);
    mach_vm_address_t start = (mach_vm_address_t)code;
    mach_vm_size_t span = 0;
    vm_region_basic_info_data_64_t info;
    mach_msg_type_number_t count = VM_REGION_BASIC_INFO_COUNT_64;
    mach_port_t port = MACH_PORT_NULL;
    kern_return_t rc = mach_vm_region(mach_task_self(), &start, &span, VM_REGION_BASIC_INFO_64,
                                     (vm_region_info_t)&info, &count, &port);
    if (port != MACH_PORT_NULL) mach_port_deallocate(mach_task_self(), port);
    if (!code || rc != KERN_SUCCESS || info.protection != (VM_PROT_READ | VM_PROT_EXECUTE)
        || start > (uintptr_t)code || start + span < (uintptr_t)code + size) return NULL;
    *n = size;
    return code;
#elif defined(__linux__)
    FILE *maps = fopen("/proc/self/maps", "r");
    if (!maps) return NULL;
    char line[4096], mode[5];
    unsigned long lo, hi;
    uintptr_t symbol = (uintptr_t)smart_invoke;
    while (fgets(line, sizeof line, maps)) {
        if (sscanf(line, "%lx-%lx %4s", &lo, &hi, mode) == 3 && lo <= symbol &&
            symbol < hi && !strncmp(mode, "r-x", 3) && strstr(line, "libsmart.so")) {
            fclose(maps);
            *n = hi - lo;
            return (const unsigned char *)lo;
        }
    }
    fclose(maps);
    return NULL;
#else
#error "The optional code mapping test supports macOS and Linux"
#endif
}
