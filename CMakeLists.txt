# The C and C++ faces of the Hoxorion plugin SDK, for CMake.
#
#   add_subdirectory(hoxorion-sdk)
#   target_link_libraries(my_plugin PRIVATE hoxorion::cpp)   # or hoxorion::c
#
# Both are header-only; linking one only sets the include path (and, for C++, the
# standard). Rust plugins use the crate in rust/ instead.
cmake_minimum_required(VERSION 3.16)
project(hoxorion_sdk LANGUAGES C CXX)

add_library(hoxorion_c INTERFACE)
add_library(hoxorion::c ALIAS hoxorion_c)
target_include_directories(hoxorion_c INTERFACE ${CMAKE_CURRENT_SOURCE_DIR}/c/include)
target_compile_features(hoxorion_c INTERFACE c_std_11)

add_library(hoxorion_cpp INTERFACE)
add_library(hoxorion::cpp ALIAS hoxorion_cpp)
target_include_directories(hoxorion_cpp INTERFACE ${CMAKE_CURRENT_SOURCE_DIR}/cpp/include)
target_link_libraries(hoxorion_cpp INTERFACE hoxorion_c)
target_compile_features(hoxorion_cpp INTERFACE cxx_std_17)

option(HOXORION_SDK_EXAMPLES "Build the C and C++ example plugins" OFF)
if(HOXORION_SDK_EXAMPLES)
  # Only the exports a plugin means to export.
  set(CMAKE_C_VISIBILITY_PRESET hidden)
  set(CMAKE_CXX_VISIBILITY_PRESET hidden)
  add_library(hello_c SHARED c/examples/hello.c)
  target_link_libraries(hello_c PRIVATE hoxorion::c)
  find_package(Threads REQUIRED)
  add_library(hello_cpp SHARED cpp/examples/hello.cpp)
  target_link_libraries(hello_cpp PRIVATE hoxorion::cpp Threads::Threads)
endif()
