package main

/*
#include <stdlib.h>
#include "smart.h"
*/
import "C"
import (
	"bufio"
	"fmt"
	"os"
	"runtime"
	"strings"
	"unsafe"
)

func run(h *C.SmartRuntimeHandle, row []string) {
	cstr := func(s string) *C.char { return C.CString(s) }
	a := cstr(row[1])
	defer C.free(unsafe.Pointer(a))
	var r *C.char
	switch row[0] {
	case "R":
		r = C.smart_register_envelope(h, a)
	case "S":
		r = C.smart_stage_patch(h, a)
	case "A":
		r = C.smart_activate_patch(h, a)
		runtime.GC()
	case "I":
		b, ctx := cstr(row[2]), cstr("{}")
		defer C.free(unsafe.Pointer(b))
		defer C.free(unsafe.Pointer(ctx))
		r = C.smart_invoke(h, a, b, ctx)
	default:
		panic("unsupported operation")
	}
	fmt.Println(C.GoString(r))
	C.smart_free_str(r)
}
func main() {
	in := bufio.NewScanner(os.Stdin)
	in.Buffer(make([]byte, 1024), 1<<20)
	if !in.Scan() {
		panic("missing key")
	}
	k := C.CString(in.Text())
	h := C.smart_runtime_new(k)
	C.free(unsafe.Pointer(k))
	if h == nil {
		panic("invalid key")
	}
	defer C.smart_runtime_free(h)
	for in.Scan() {
		run(h, strings.Split(in.Text(), "\t"))
	}
	if err := in.Err(); err != nil {
		panic(err)
	}
}
