cmake_minimum_required(VERSION 3.24)
set(CMAKE_MSVC_RUNTIME_LIBRARY MultiThreaded)
project(ClearDeskCapture LANGUAGES C CXX RC)
if(NOT MSVC)
    message(FATAL_ERROR "ClearDesk Capture requires MSVC and the Windows SDK")
endif()

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_ARCHIVE_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/lib")
set(BUILD_SHARED_LIBS OFF)

get_filename_component(third_party "${CMAKE_CURRENT_SOURCE_DIR}/../../../third_party" ABSOLUTE)
set(snowair "${third_party}/snowair/Native/Src")
set(ling "${third_party}/ling")
foreach(feature IN ITEMS ANIM_UTILS CWEBP DWEBP GIF2WEBP IMG2WEBP VWEBP WEBPINFO LIBWEBPMUX WEBPMUX EXTRAS)
    set(WEBP_BUILD_${feature} OFF CACHE BOOL "" FORCE)
endforeach()
add_subdirectory("${third_party}/libwebp" libwebp EXCLUDE_FROM_ALL)
set(ZXING_WRITERS OFF CACHE STRING "" FORCE)
set(ZXING_EXAMPLES OFF CACHE BOOL "" FORCE)
set(ZXING_C_API OFF CACHE BOOL "" FORCE)
set(ZXING_LINK_CPP_STATICALLY ON CACHE BOOL "" FORCE)
add_subdirectory("${third_party}/zxing" zxing EXCLUDE_FROM_ALL)
set_property(TARGET ZXing PROPERTY DISABLE_PRECOMPILE_HEADERS ON)

file(GLOB_RECURSE sources CONFIGURE_DEPENDS "${snowair}/*.cpp")
list(REMOVE_ITEM sources "${snowair}/main.cpp" "${snowair}/SelfTest.cpp" "${snowair}/Tray.cpp" "${snowair}/SingleInstance.cpp")
file(GLOB_RECURSE ling_sources CONFIGURE_DEPENDS "${ling}/src/*.cpp" "${ling}/yoga/*.cpp")
add_library(cleardesk_capture STATIC
    bridge.cpp ${sources} ${ling_sources}
    "${snowair}/Win/cgif/cgif.c" "${snowair}/Win/cgif/cgif_raw.c" "${snowair}/Win/cgif/cgif_rgb.c")
target_include_directories(cleardesk_capture PRIVATE "${snowair}" "${ling}" "${ling}/yoga")
target_compile_definitions(cleardesk_capture PRIVATE UNICODE _UNICODE NOMINMAX WIN32_LEAN_AND_MEAN)
target_compile_options(cleardesk_capture PRIVATE /utf-8 /MP6 "$<$<COMPILE_LANGUAGE:CXX>:/EHsc;/permissive-;/O1>")
target_link_libraries(cleardesk_capture PRIVATE webp ZXing::ZXing)

# No secondary VERSIONINFO or app icon: those belong to ClearDesk's main resource file.
# RC does not consistently decode non-ASCII paths written by build generators.
file(MAKE_DIRECTORY "${CMAKE_BINARY_DIR}/capture-assets")
foreach(asset IN ITEMS SnowAirIcons.ttf lang.zh-CN.json lang.en-US.json)
    configure_file("${snowair}/Res/${asset}" "${CMAKE_BINARY_DIR}/capture-assets/${asset}" COPYONLY)
endforeach()
configure_file("${third_party}/snowair/images/About.png" "${CMAKE_BINARY_DIR}/capture-assets/About.png" COPYONLY)
configure_file(capture.rc.in "${CMAKE_BINARY_DIR}/capture.rc" COPYONLY)
set(capture_res "${CMAKE_BINARY_DIR}/capture.res")
add_custom_command(OUTPUT "${capture_res}"
    COMMAND "${CMAKE_RC_COMPILER}" /nologo /fo "${capture_res}" "${CMAKE_BINARY_DIR}/capture.rc"
    DEPENDS "${CMAKE_BINARY_DIR}/capture.rc" "${snowair}/Res/SnowAirIcons.ttf"
            "${snowair}/Res/lang.zh-CN.json" "${snowair}/Res/lang.en-US.json"
            "${third_party}/snowair/images/About.png"
    WORKING_DIRECTORY "${CMAKE_BINARY_DIR}"
    VERBATIM)
add_custom_target(cleardesk_capture_resources DEPENDS "${capture_res}")
add_dependencies(cleardesk_capture cleardesk_capture_resources)

# Run explicitly from a fixture directory containing plugin/ocr-{models,runtime}.
add_executable(capture_bench EXCLUDE_FROM_ALL tests/capture_bench.cpp)
target_include_directories(capture_bench PRIVATE "${snowair}" "${ling}" "${ling}/yoga")
target_compile_definitions(capture_bench PRIVATE UNICODE _UNICODE NOMINMAX WIN32_LEAN_AND_MEAN)
target_compile_options(capture_bench PRIVATE /utf-8 /EHsc /permissive-)
add_library(capture_test_deps INTERFACE)
target_link_libraries(capture_test_deps INTERFACE cleardesk_capture dwmapi shcore uxtheme windowsapp
    comctl32 comdlg32 windowscodecs imm32 version mf mfreadwrite mfplat mfuuid ntdll
    uiautomationcore oleacc oleaut32 winmm winhttp shlwapi d2d1 d3d11 dxgi dwrite
    CoreMessaging dcomp runtimeobject propsys crypt32 msimg32 advapi32 uuid)

target_link_libraries(capture_bench PRIVATE capture_test_deps)
add_executable(translation_render EXCLUDE_FROM_ALL tests/translation_render.cpp)
target_include_directories(translation_render PRIVATE "${snowair}" "${ling}" "${ling}/yoga")
target_compile_definitions(translation_render PRIVATE UNICODE _UNICODE NOMINMAX WIN32_LEAN_AND_MEAN)
target_compile_options(translation_render PRIVATE /utf-8 /EHsc /permissive-)
target_link_libraries(translation_render PRIVATE capture_test_deps)
