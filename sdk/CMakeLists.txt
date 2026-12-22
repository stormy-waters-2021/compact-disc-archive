cmake_minimum_required(VERSION 3.20)
project(cdla_sdk LANGUAGES C CXX)
enable_testing()

# Cargo tracks changes to the reader, dependencies and build scripts.
find_program(CARGO cargo REQUIRED)
get_filename_component(root "${CMAKE_CURRENT_SOURCE_DIR}/.." ABSOLUTE)
set(output "${CMAKE_CURRENT_BINARY_DIR}/cargo/release")
set(shared "${output}/${CMAKE_SHARED_LIBRARY_PREFIX}cdla${CMAKE_SHARED_LIBRARY_SUFFIX}")
set(static "${output}/${CMAKE_STATIC_LIBRARY_PREFIX}cdla${CMAKE_STATIC_LIBRARY_SUFFIX}")
if(WIN32)
    set(implib "${output}/cdla.dll.lib")
elseif(APPLE)
    # Set the install name at link time, before the dylib is signed.
    set(install_name "@rpath/libcdla.dylib")
    set(link_args -- -C "link-arg=-Wl,-install_name,${install_name}")
endif()
add_custom_target(build_cdla ALL
    COMMAND "${CARGO}" rustc --locked --release -p cdla-sdk --lib
            --target-dir "${CMAKE_CURRENT_BINARY_DIR}/cargo" ${link_args}
    WORKING_DIRECTORY "${root}"
    BYPRODUCTS "${shared}" "${static}" ${implib}
    VERBATIM)
add_library(cdla::cdla SHARED IMPORTED GLOBAL)
add_dependencies(cdla::cdla build_cdla)
set_target_properties(cdla::cdla PROPERTIES
    IMPORTED_LOCATION "${shared}" IMPORTED_IMPLIB "${implib}"
    INTERFACE_INCLUDE_DIRECTORIES "${CMAKE_CURRENT_SOURCE_DIR}/include")
if(APPLE)
    # CMake needs the install name at configure time to add the clients' rpath.
    set_property(TARGET cdla::cdla PROPERTY IMPORTED_SONAME "${install_name}")
endif()

function(cdla_client name source)
    add_executable(${name} "${source}")
    target_link_libraries(${name} PRIVATE cdla::cdla)
endfunction()
cdla_client(cdla_read examples/read.c)
cdla_client(cdla_swap examples/swap.cpp)
target_compile_features(cdla_swap PRIVATE cxx_std_17)
cdla_client(cdla_test tests/reader.c)
set(samples "${root}/tests/fixtures")
add_test(NAME single COMMAND cdla_read "${samples}/one.cdla")
add_test(NAME swap COMMAND cdla_swap "${samples}/pair.cdlas")
add_test(NAME reader COMMAND cdla_test "${samples}/one.cdla" "${samples}/pair.cdlas"
    "${samples}/playback.cdlas")
# Exercise the command-line path conversion in all three clients.
set(unicode_samples "${CMAKE_CURRENT_BINARY_DIR}/Café-日本")
foreach(sample IN ITEMS one.cdla pair.cdlas playback.cdlas)
    configure_file("${samples}/${sample}" "${unicode_samples}/${sample}" COPYONLY)
endforeach()
add_test(NAME single_unicode COMMAND cdla_read "${unicode_samples}/one.cdla")
add_test(NAME swap_unicode COMMAND cdla_swap "${unicode_samples}/pair.cdlas")
add_test(NAME reader_unicode COMMAND cdla_test "${unicode_samples}/one.cdla"
    "${unicode_samples}/pair.cdlas" "${unicode_samples}/playback.cdlas")
if(WIN32)
    add_custom_command(TARGET build_cdla POST_BUILD
        COMMAND ${CMAKE_COMMAND} -E make_directory "${CMAKE_CURRENT_BINARY_DIR}/$<CONFIG>"
        COMMAND ${CMAKE_COMMAND} -E copy_if_different "${shared}" "${CMAKE_CURRENT_BINARY_DIR}/$<CONFIG>/")
    set_target_properties(cdla_read cdla_swap cdla_test PROPERTIES
        RUNTIME_OUTPUT_DIRECTORY "${CMAKE_CURRENT_BINARY_DIR}/$<CONFIG>")
endif()

if(WIN32)
    install(FILES "${shared}" DESTINATION bin)
else()
    install(FILES "${shared}" DESTINATION lib)
endif()
install(FILES "${static}" ${implib} DESTINATION lib)
install(FILES include/cdla.h DESTINATION include)
install(FILES cdlaConfig.cmake DESTINATION lib/cmake/cdla)
install(FILES "${root}/LICENSE.txt" "${root}/THIRD_PARTY_LICENSES.txt" DESTINATION .)
install(FILES README.md DESTINATION .)
install(DIRECTORY examples DESTINATION .)
install(FILES "${samples}/one.cdla" "${samples}/pair.cdlas" DESTINATION samples)
