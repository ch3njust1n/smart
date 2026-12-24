require 'fiddle/import'
module Smart
  extend Fiddle::Importer
  dlload ARGV.fetch(0)
  extern 'void* smart_runtime_new(char*)'
  extern 'void smart_runtime_free(void*)'
  extern 'void smart_free_str(void*)'
  %w[register_envelope stage_patch activate_patch].each do |op|
    extern "void* smart_#{op}(void*, char*)"
  end
  extern 'void* smart_invoke(void*, char*, char*, char*)'
end
names = { 'R' => :smart_register_envelope, 'S' => :smart_stage_patch,
          'A' => :smart_activate_patch, 'I' => :smart_invoke }
h = Smart.smart_runtime_new(STDIN.readline.chomp)
begin
  STDIN.each_line do |line|
    op, *args = line.chomp.split("\t")
    args << '{}' if op == 'I'
    p = Smart.public_send(names.fetch(op), h, *args)
    puts p.to_s
    Smart.smart_free_str(p)
    GC.start if op == 'A'
  end
ensure
  Smart.smart_runtime_free(h)
end
