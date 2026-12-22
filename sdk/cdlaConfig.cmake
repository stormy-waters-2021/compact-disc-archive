if(TARGET cdla::cdla)
    return()
endif()
get_filename_component(_cdla_prefix "${CMAKE_CURRENT_LIST_DIR}/../../.." ABSOLUTE)
add_library(cdla::cdla SHARED IMPORTED)
if(WIN32)
    set_target_properties(cdla::cdla PROPERTIES
        IMPORTED_LOCATION "${_cdla_prefix}/bin/cdla.dll"
        IMPORTED_IMPLIB "${_cdla_prefix}/lib/cdla.dll.lib")
    if(MSVC)
        add_library(cdla::static STATIC IMPORTED)
        set_target_properties(cdla::static PROPERTIES
            IMPORTED_LOCATION "${_cdla_prefix}/lib/cdla.lib"
            INTERFACE_INCLUDE_DIRECTORIES "${_cdla_prefix}/include"
            INTERFACE_LINK_LIBRARIES "legacy_stdio_definitions;kernel32;ntdll;userenv;ws2_32;dbghelp;synchronization")
    endif()
else()
    set_target_properties(cdla::cdla PROPERTIES
        IMPORTED_LOCATION "${_cdla_prefix}/lib/libcdla${CMAKE_SHARED_LIBRARY_SUFFIX}")
    if(APPLE)
        set_property(TARGET cdla::cdla PROPERTY IMPORTED_SONAME "@rpath/libcdla.dylib")
    endif()
endif()
set_target_properties(cdla::cdla PROPERTIES INTERFACE_INCLUDE_DIRECTORIES "${_cdla_prefix}/include")
unset(_cdla_prefix)
