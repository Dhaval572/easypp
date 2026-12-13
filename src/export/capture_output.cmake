cmake_minimum_required(VERSION 3.25)

# Arguments after `cmake -Doutput=... -P <script> --` are the tool and its arguments.
math(EXPR last "${CMAKE_ARGC} - 1")
foreach(index RANGE 5 ${last})
  string(REPLACE ";" "\\;" argument "${CMAKE_ARGV${index}}")
  list(APPEND command "${argument}")
endforeach()

execute_process(COMMAND ${command} OUTPUT_FILE "${output}.tmp" RESULT_VARIABLE result)
if(NOT result STREQUAL "0")
  file(REMOVE "${output}.tmp")
  message(FATAL_ERROR "Failed to generate ${output}: ${result}")
endif()
file(RENAME "${output}.tmp" "${output}")
