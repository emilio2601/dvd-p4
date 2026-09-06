#![allow(unsafe_code)]

use core::{ffi::c_void, ptr};

use esp_idf_svc::sys::{
    ESP_OK, esp_line_endings_t_ESP_LINE_ENDINGS_LF, esp_task_wdt_config_t,
    esp_task_wdt_reconfigure, esp_vfs_dev_uart_port_set_rx_line_endings,
    esp_vfs_dev_uart_use_driver, uart_driver_install, uart_is_driver_installed, uart_port_t,
    uart_port_t_UART_NUM_0, uart_read_bytes, uart_set_baudrate, uart_wait_tx_done,
};

const UART_PORT: uart_port_t = uart_port_t_UART_NUM_0;
const UART_PORT_INDEX: i32 = 0;
const UART_BAUD: u32 = 2_000_000;
const TX_BUFFER_BYTES: i32 = 2 * 1024;
const RX_BUFFER_BYTES: i32 = 64 * 1024;
const IO_TIMEOUT_TICKS: u32 = 1_000;
const MAX_READ_BYTES: usize = 4 * 1024;

pub fn install_buffered_console() -> Result<(), String> {
    // SAFETY: Installation happens once before other threads use the console.
    // ESP-IDF owns the ring buffers after success; the null queue pointer asks
    // the driver not to create an event queue.
    unsafe {
        if !uart_is_driver_installed(UART_PORT) {
            let result = uart_driver_install(
                UART_PORT,
                RX_BUFFER_BYTES,
                TX_BUFFER_BYTES,
                0,
                ptr::null_mut(),
                0,
            );
            if result != ESP_OK {
                return Err(format!(
                    "UART0 driver install failed with ESP-IDF error {result}"
                ));
            }
        }
        let result = uart_set_baudrate(UART_PORT, UART_BAUD);
        if result != ESP_OK {
            return Err(format!(
                "UART0 baud-rate setup failed with ESP-IDF error {result}"
            ));
        }

        // Keep command newlines unchanged and route the primary console VFS
        // through the interrupt-driven UART0 driver.
        let result = esp_vfs_dev_uart_port_set_rx_line_endings(
            UART_PORT_INDEX,
            esp_line_endings_t_ESP_LINE_ENDINGS_LF,
        );
        if result != 0 {
            return Err(format!("UART0 VFS line-ending setup failed: {result}"));
        }
        esp_vfs_dev_uart_use_driver(UART_PORT_INDEX);
    }
    Ok(())
}

pub fn extend_benchmark_watchdog() -> Result<(), String> {
    let config = esp_task_wdt_config_t {
        timeout_ms: 60_000,
        idle_core_mask: 0b11,
        trigger_panic: false,
    };
    // SAFETY: app_main runs after ESP-IDF initializes the scheduler and task
    // watchdog. This feature has a single caller during startup.
    let result = unsafe { esp_task_wdt_reconfigure(&config) };
    if result == ESP_OK {
        Ok(())
    } else {
        Err(format!(
            "task-watchdog benchmark setup failed with ESP-IDF error {result}"
        ))
    }
}

pub fn read_exact_raw(destination: &mut [u8]) -> Result<(), String> {
    let mut offset = 0;
    while offset < destination.len() {
        let remaining = destination.len() - offset;
        let request = u32::try_from(remaining.min(MAX_READ_BYTES)).unwrap_or(MAX_READ_BYTES as u32);
        // SAFETY: The pointer covers `request` writable bytes inside
        // `destination`. The call is synchronous and cannot outlive the slice.
        let count = unsafe {
            uart_read_bytes(
                UART_PORT,
                destination[offset..].as_mut_ptr().cast::<c_void>(),
                request,
                IO_TIMEOUT_TICKS,
            )
        };
        if count < 0 {
            return Err(format!(
                "UART0 read failed after {offset} bytes with result {count}"
            ));
        }
        if count == 0 {
            return Err(format!(
                "UART0 receive timed out after {offset} of {} bytes",
                destination.len()
            ));
        }
        offset += usize::try_from(count).map_err(|_| "invalid UART0 read count")?;
    }
    Ok(())
}

pub fn flush_output() -> Result<(), String> {
    // SAFETY: UART0's driver is installed before this module is used. The call
    // only waits for the driver's owned TX ring and hardware FIFO to empty.
    let result = unsafe { uart_wait_tx_done(UART_PORT, IO_TIMEOUT_TICKS) };
    if result == ESP_OK {
        Ok(())
    } else {
        Err(format!(
            "UART0 output flush failed with ESP-IDF error {result}"
        ))
    }
}
