include(GNUInstallDirs)
include(CMakePackageConfigHelpers)

function(easypp_install_cmake_package name)
  set(package_dir "${CMAKE_INSTALL_LIBDIR}/cmake/${name}")
  set(output_dir "${CMAKE_CURRENT_BINARY_DIR}/package")
  configure_package_config_file(
    "${PROJECT_SOURCE_DIR}/cmake/${name}Config.cmake.in"
    "${output_dir}/${name}Config.cmake"
    INSTALL_DESTINATION "${package_dir}"
  )
  install(FILES "${output_dir}/${name}Config.cmake" DESTINATION "${package_dir}")
  if(NOT "${PROJECT_VERSION}" STREQUAL "")
    install(FILES "${PROJECT_SOURCE_DIR}/cmake/${name}ConfigVersion.cmake" DESTINATION "${package_dir}")
  endif()
endfunction()

function(easypp_install_pkg_config name)
  set(output_dir "${CMAKE_CURRENT_BINARY_DIR}/package")
  set(pc_dir "${CMAKE_INSTALL_FULL_LIBDIR}/pkgconfig")
  file(RELATIVE_PATH EASYPP_PC_PREFIX "${pc_dir}" "${CMAKE_INSTALL_PREFIX}")
  file(RELATIVE_PATH EASYPP_PC_INCLUDE "${pc_dir}" "${CMAKE_INSTALL_FULL_INCLUDEDIR}")
  configure_file("${PROJECT_SOURCE_DIR}/cmake/${name}.pc.in" "${output_dir}/${name}.pc.in" @ONLY)
  file(GENERATE OUTPUT "${output_dir}/$<CONFIG>/${name}.pc" INPUT "${output_dir}/${name}.pc.in")
  install(FILES "${output_dir}/$<CONFIG>/${name}.pc" DESTINATION "${CMAKE_INSTALL_LIBDIR}/pkgconfig")
endfunction()
