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
endfunction()

idf_component_register(
    SRCS "tinyusb_shim.c"
    INCLUDE_DIRS "include"
    REQUIRES espressif__esp_tinyusb esp_timer freertos
)
