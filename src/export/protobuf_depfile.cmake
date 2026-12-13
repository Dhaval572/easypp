# protoc writes literal paths and separates prerequisites with continuations.
# Escape each path before passing the depfile to CMake's chosen build tool.
file(READ "${depfile}" raw)
string(FIND "${raw}" ": " separator)
if(separator LESS 0)
  message(FATAL_ERROR "protoc wrote an invalid dependency file at ${depfile}")
endif()
math(EXPR start "${separator} + 2")
string(SUBSTRING "${raw}" ${start} -1 prerequisites)
string(REPLACE ";" "\\;" prerequisites "${prerequisites}")
string(REPLACE "\\\n " ";" prerequisites "${prerequisites}")
write_depfile("${depfile}" "${output}" "${prerequisites}")
