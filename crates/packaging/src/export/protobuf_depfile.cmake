# protoc writes literal paths and separates prerequisites with continuations.
# Escape each path before passing the depfile to CMake's chosen build tool.
read_depfile(protoc)
string(REPLACE "\\\n " ";" prerequisites "${prerequisites}")
write_depfile("${depfile}" "${output}" "${prerequisites}")
