if(COMMAND idf_build_set_property)
    idf_build_set_property(
        INCLUDE_DIRECTORIES
        "${CMAKE_CURRENT_SOURCE_DIR}/include"
        APPEND
    )
    cmake_language(
        DEFER DIRECTORY "${CMAKE_SOURCE_DIR}"
        CALL dvd_p4_prepend_tinyusb_bindgen_compat
    )
endif()

function(dvd_p4_prepend_tinyusb_bindgen_compat)
    if(TARGET libespidf.elf)
        target_include_directories(
            libespidf.elf
            BEFORE PRIVATE
            "${CMAKE_CURRENT_FUNCTION_LIST_DIR}/include"
        )
    endif()
    idf_component_get_property(tinyusb_lib espressif__tinyusb COMPONENT_LIB)
    idf_component_get_property(tinyusb_dir espressif__tinyusb COMPONENT_DIR)
    # Only the FIFO translation unit uses the platform copy function.
    set_property(SOURCE "${tinyusb_dir}/src/common/tusb_fifo.c"
        TARGET_DIRECTORY "${tinyusb_lib}" APPEND PROPERTY
        COMPILE_DEFINITIONS "memcpy=dvd_p4_tinyusb_copy")
endfunction()

idf_component_register(
    # TinyUSB references the FIFO copy from an earlier static archive.
    WHOLE_ARCHIVE
    SRCS "tinyusb_shim.c" "tinyusb_copy.c"
    INCLUDE_DIRS "include"
    REQUIRES espressif__esp_tinyusb esp_timer freertos
)
