cmake_minimum_required(VERSION 3.25)

# C++ Bison skeletons can emit different headers according to the grammar
# and Bison version. Keep track of the files actually emitted by each parser.
set(manifest "${parser_dir}/.easypp-outputs")
string(SHA256 command "${bison};${arguments}")
if(EXISTS "${manifest}"
    AND "${manifest}" IS_NEWER_THAN "${grammar}"
    AND "${manifest}" IS_NEWER_THAN "${bison}"
    AND "${manifest}" IS_NEWER_THAN "${CMAKE_SCRIPT_MODE_FILE}")
  file(STRINGS "${manifest}" outputs)
  if(outputs)
    list(POP_FRONT outputs previous_command)
    if(command STREQUAL previous_command)
      set(complete TRUE)
      foreach(output IN LISTS outputs)
        if(NOT EXISTS "${parser_dir}/${output}")
          set(complete FALSE)
        endif()
      endforeach()
      if(complete)
        return()
      endif()
    endif()
  endif()
endif()

# Each parser has a private output directory. Clear obsolete auxiliary headers
# before generating so rules that stop producing them cannot reuse stale files.
file(REMOVE_RECURSE "${parser_dir}")
file(MAKE_DIRECTORY "${parser_dir}")
message(STATUS "Generating Bison parser from ${grammar}")
execute_process(COMMAND "${bison}" ${arguments} COMMAND_ERROR_IS_FATAL ANY)
file(GLOB_RECURSE outputs RELATIVE "${parser_dir}" "${parser_dir}/*")
string(REPLACE ";" "\n" outputs "${outputs}")
file(WRITE "${manifest}" "${command}\n${outputs}\n")
