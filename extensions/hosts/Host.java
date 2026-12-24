import java.io.*;
import java.lang.foreign.*;
import java.lang.invoke.MethodHandle;
import java.util.*;
import static java.lang.foreign.ValueLayout.ADDRESS;

// Java 21 preview Foreign Function & Memory API.
class Host {
    static SymbolLookup lib;
    static MethodHandle bind(String symbol, boolean returns, int arity) {
        MemoryLayout[] args = new MemoryLayout[arity];
        Arrays.fill(args, ADDRESS);
        var desc = returns ? FunctionDescriptor.of(ADDRESS, args) : FunctionDescriptor.ofVoid(args);
        return Linker.nativeLinker().downcallHandle(lib.find("smart_"+symbol).orElseThrow(), desc);
    }
    public static void main(String[] argv) throws Throwable {
        try (Arena library = Arena.ofConfined()) {
            lib = SymbolLookup.libraryLookup(argv[0], library);
            var input = new BufferedReader(new InputStreamReader(System.in, "UTF-8"));
            var h = (MemorySegment) bind("runtime_new",true,1).invoke(library.allocateUtf8String(input.readLine()));
            var ops = Map.of("R",bind("register_envelope",true,2),"S",bind("stage_patch",true,2),
                             "A",bind("activate_patch",true,2),"I",bind("invoke",true,4));
            var free = bind("free_str",false,1);
            try {
                String line;
                while ((line=input.readLine())!=null) {
                    try (Arena arena = Arena.ofConfined()) {
                        String[] t=line.split("\t");
                        var args=new ArrayList<MemorySegment>();
                        args.add(h);
                        for (int i=1;i<t.length;i++) args.add(arena.allocateUtf8String(t[i]));
                        if (t[0].equals("I")) args.add(arena.allocateUtf8String("{}"));
                        var p=(MemorySegment)ops.get(t[0]).invokeWithArguments(args);
                        try { System.out.println(p.reinterpret(Long.MAX_VALUE).getUtf8String(0)); }
                        finally { free.invoke(p); }
                        if (t[0].equals("A")) System.gc();
                    }
                }
            } finally { bind("runtime_free",false,1).invoke(h); }
        }
    }
}
