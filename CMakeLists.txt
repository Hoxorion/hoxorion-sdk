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
option(HOXORION_SDK_TESTS "Build the C and C++ tests (ctest), and the examples with them" OFF)
# Sanitizers for the tests, as -fsanitize takes them: "address,undefined" catches leaks,
# overflows and undefined behaviour; "thread" catches data races. Empty builds without.
set(HOXORION_SDK_SANITIZE "" CACHE STRING "Sanitizers for the tests (-fsanitize=...)")

if(HOXORION_SDK_TESTS)
  set(HOXORION_SDK_EXAMPLES ON)
  if(HOXORION_SDK_SANITIZE)
    add_compile_options(-fsanitize=${HOXORION_SDK_SANITIZE} -fno-sanitize-recover=all
                        -fno-omit-frame-pointer -g)
    add_link_options(-fsanitize=${HOXORION_SDK_SANITIZE})
  endif()
  # Warnings are errors in everything the SDK ships or tests.
  add_compile_options(-Wall -Wextra -Wpedantic -Werror)
endif()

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

if(HOXORION_SDK_TESTS)
  enable_testing()
  find_package(Threads REQUIRED)
  # A stand-in server, and one plugin per language for it to load.
  add_executable(hoxorion_test_host tests/host.c)
  target_link_libraries(hoxorion_test_host PRIVATE hoxorion::c Threads::Threads ${CMAKE_DL_LIBS})
  # Linked as C++, so a sanitizer runtime sees the C++ runtime the plugin throws through.
  set_target_properties(hoxorion_test_host PROPERTIES LINKER_LANGUAGE CXX)
  add_library(hoxorion_test_c MODULE tests/c_plugin.c)
  target_link_libraries(hoxorion_test_c PRIVATE hoxorion::c Threads::Threads)
  add_library(hoxorion_test_cpp MODULE tests/cpp_plugin.cpp)
  target_link_libraries(hoxorion_test_cpp PRIVATE hoxorion::cpp Threads::Threads)
  add_test(NAME c COMMAND hoxorion_test_host $<TARGET_FILE:hoxorion_test_c> c)
  add_test(NAME cpp COMMAND hoxorion_test_host $<TARGET_FILE:hoxorion_test_cpp> cpp)
  # work.h and work.hpp against a smallest server of their own (tests/fake_host.h).
  add_executable(hoxorion_work_c tests/work_test.c)
  target_link_libraries(hoxorion_work_c PRIVATE hoxorion::c Threads::Threads)
  add_executable(hoxorion_work_cpp tests/work_test.cpp)
  target_link_libraries(hoxorion_work_cpp PRIVATE hoxorion::cpp Threads::Threads)
  add_test(NAME work_c COMMAND hoxorion_work_c)
  add_test(NAME work_cpp COMMAND hoxorion_work_cpp)
  # A leak is a failure, and a sanitizer report stops the test.
  set_tests_properties(c cpp work_c work_cpp PROPERTIES ENVIRONMENT
    "ASAN_OPTIONS=detect_leaks=1:abort_on_error=0;UBSAN_OPTIONS=print_stacktrace=1:halt_on_error=1;TSAN_OPTIONS=halt_on_error=1")
endif()
