//! Apple framework ownership and SCSI task calls.
//!
//! Bindings come from the installed macOS SDK. See `README.md` for the API
//! headers. All raw Apple pointers stay in this module.
#![allow(unsafe_code)]

use std::{
    ffi::{CStr, c_void},
    mem::MaybeUninit,
    path::{Path, PathBuf},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI32, Ordering},
    },
    time::{Duration, Instant},
};

use crate::MacScsiError;

#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    improper_ctypes,
    unsafe_op_in_unsafe_fn,
    clippy::all,
    clippy::pedantic
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/apple_ffi.rs"));
}

const IO_NO_RESOURCES: u32 = 0xe000_02be;
const IO_NO_MEMORY: u32 = 0xe000_02bd;
const IO_NOT_FOUND: u32 = 0xe000_02f0;
const IO_UNSUPPORTED: u32 = 0xe000_02c7;
const IO_TIMEOUT: u32 = 0xe000_02d6;
const CHECK_CONDITION: u32 = 2;
const BSD_NAME_BYTES: usize = 32;
const _: [(); 18] = [(); std::mem::size_of::<sys::SCSI_Sense_Data>()];

const MMC_CLIENT_UUID: [u8; 16] = [
    0x97, 0xab, 0xcf, 0x2c, 0x23, 0xcc, 0x11, 0xd5, 0xa0, 0xe8, 0x00, 0x30, 0x65, 0x70, 0x48, 0x66,
];
const PLUGIN_INTERFACE_UUID: [u8; 16] = [
    0xc2, 0x44, 0xe8, 0x58, 0x10, 0x9c, 0x11, 0xd4, 0x91, 0xd4, 0x00, 0x50, 0xe4, 0xc6, 0x42, 0x6f,
];
const MMC_INTERFACE_UUID: [u8; 16] = [
    0x1f, 0x65, 0x11, 0x06, 0x23, 0xcc, 0x11, 0xd5, 0xbb, 0xdb, 0x00, 0x30, 0x65, 0x70, 0x48, 0x66,
];

fn io_error(operation: &'static str, code: u32) -> MacScsiError {
    MacScsiError::IoKit { operation, code }
}

fn uuid(bytes: [u8; 16]) -> sys::CFUUIDRef {
    // SAFETY: The SDK returns a process-lifetime constant UUID for these bytes.
    unsafe {
        sys::CFUUIDGetConstantUUIDWithBytes(
            ptr::null(),
            bytes[0],
            bytes[1],
            bytes[2],
            bytes[3],
            bytes[4],
            bytes[5],
            bytes[6],
            bytes[7],
            bytes[8],
            bytes[9],
            bytes[10],
            bytes[11],
            bytes[12],
            bytes[13],
            bytes[14],
            bytes[15],
        )
    }
}

struct IoObject(sys::io_object_t);

impl IoObject {
    fn new(value: sys::io_object_t) -> Option<Self> {
        (value != 0).then_some(Self(value))
    }
}

impl Drop for IoObject {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: This wrapper owns one IOKit reference.
            unsafe { sys::IOObjectRelease(self.0) };
        }
    }
}

struct CfObject(sys::CFTypeRef);

impl CfObject {
    fn new(value: sys::CFTypeRef) -> Option<Self> {
        // Create the owner only for a live pointer. Dropping a null owner
        // calls CFRelease with null and traps on macOS.
        (!value.is_null()).then(|| Self(value))
    }

    fn string(value: &CStr) -> Result<Self, MacScsiError> {
        // SAFETY: The NUL-terminated name is live for the call. Create returns
        // one reference, which this wrapper releases.
        let value = unsafe {
            sys::CFStringCreateWithCString(
                sys::kCFAllocatorDefault,
                value.as_ptr(),
                sys::kCFStringEncodingUTF8,
            )
        };
        Self::new(value.cast()).ok_or_else(|| io_error("create property key", IO_NO_MEMORY))
    }
}

impl Drop for CfObject {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns one CoreFoundation reference.
        unsafe { sys::CFRelease(self.0) };
    }
}

fn property(entry: sys::io_registry_entry_t, key: &CStr) -> Result<Option<CfObject>, MacScsiError> {
    let key = CfObject::string(key)?;
    // SAFETY: entry is a live registry object; key is a live CFString.
    let value = unsafe {
        sys::IORegistryEntryCreateCFProperty(entry, key.0.cast(), sys::kCFAllocatorDefault, 0)
    };
    Ok(CfObject::new(value))
}

fn collect_media(
    entry: sys::io_registry_entry_t,
    paths: &mut Vec<PathBuf>,
) -> Result<(), MacScsiError> {
    // SAFETY: entry is live for this recursive call.
    let is_media = unsafe { sys::IOObjectConformsTo(entry, c"IOMedia".as_ptr()) != 0 };
    if is_media && let Some(whole) = property(entry, c"Whole")? {
        // SAFETY: The type check precedes the CFBoolean cast.
        let is_whole = unsafe {
            sys::CFGetTypeID(whole.0) == sys::CFBooleanGetTypeID()
                && sys::CFBooleanGetValue(whole.0.cast()) != 0
        };
        if is_whole && let Some(name) = property(entry, c"BSD Name")? {
            // SAFETY: The type check precedes the CFString cast. The
            // fixed slot bounds the SDK write and starts zeroed.
            if unsafe { sys::CFGetTypeID(name.0) == sys::CFStringGetTypeID() } {
                let mut bytes = [0_i8; BSD_NAME_BYTES];
                let ok = unsafe {
                    sys::CFStringGetCString(
                        name.0.cast(),
                        bytes.as_mut_ptr(),
                        sys::CFIndex::try_from(BSD_NAME_BYTES)
                            .expect("fixed name bound fits CFIndex"),
                        sys::kCFStringEncodingUTF8,
                    )
                };
                if ok == 0 {
                    return Err(MacScsiError::InvalidCompletion(
                        "optical drive name is too long",
                    ));
                }
                // SAFETY: CFStringGetCString wrote a NUL-terminated
                // string into the bounded slot on success.
                let name = unsafe { CStr::from_ptr(bytes.as_ptr()) }
                    .to_str()
                    .map_err(|_| MacScsiError::InvalidCompletion("non-UTF-8 drive name"))?;
                paths.push(Path::new("/dev").join(name));
            }
        }
    }
    let mut children = 0;
    // SAFETY: entry is live; children is writable. The iterator owns each
    // returned child reference until it is wrapped and released.
    let code = unsafe {
        sys::IORegistryEntryGetChildIterator(entry, c"IOService".as_ptr(), &raw mut children)
    };
    if code != 0 {
        return Err(io_error("enumerate optical media", code.cast_unsigned()));
    }
    let children = IoObject(children);
    loop {
        // SAFETY: children owns a live IOKit iterator.
        let Some(child) = IoObject::new(unsafe { sys::IOIteratorNext(children.0) }) else {
            break;
        };
        collect_media(child.0, paths)?;
    }
    Ok(())
}

pub(crate) fn optical_drives() -> Result<Vec<PathBuf>, MacScsiError> {
    // SAFETY: IOServiceMatching returns a dictionary consumed by the matching
    // call. The C string is static and NUL-terminated.
    let matching = unsafe { sys::IOServiceMatching(c"IODVDServices".as_ptr()) };
    if matching.is_null() {
        return Err(io_error("list optical drives", IO_NO_RESOURCES));
    }
    let mut iterator = 0;
    // SAFETY: matching is transferred to IOKit; iterator is writable.
    let code = unsafe {
        sys::IOServiceGetMatchingServices(sys::kIOMainPortDefault, matching, &raw mut iterator)
    };
    if code != 0 {
        return Err(io_error("list optical drives", code.cast_unsigned()));
    }
    let iterator = IoObject(iterator);
    let mut paths = Vec::new();
    loop {
        // SAFETY: iterator owns a live IOKit iterator.
        let Some(service) = IoObject::new(unsafe { sys::IOIteratorNext(iterator.0) }) else {
            break;
        };
        collect_media(service.0, &mut paths)?;
    }
    paths.sort();
    paths.dedup();
    Ok(paths)
}

fn dvd_service(name: &CStr) -> Result<IoObject, MacScsiError> {
    // SAFETY: IOBSDNameMatching returns a dictionary consumed by the matching
    // call. The BSD name remains live for both calls.
    let matching = unsafe { sys::IOBSDNameMatching(sys::kIOMainPortDefault, 0, name.as_ptr()) };
    if matching.is_null() {
        return Err(io_error("find optical drive", IO_NO_RESOURCES));
    }
    let mut entry = IoObject::new(unsafe {
        sys::IOServiceGetMatchingService(sys::kIOMainPortDefault, matching)
    })
    .ok_or_else(|| io_error("find optical drive", IO_NOT_FOUND))?;
    loop {
        // SAFETY: entry is live and the class string is static.
        if unsafe { sys::IOObjectConformsTo(entry.0, c"IODVDServices".as_ptr()) != 0 } {
            return Ok(entry);
        }
        let mut parent = 0;
        // SAFETY: entry is live and parent is writable.
        let code = unsafe {
            sys::IORegistryEntryGetParentEntry(entry.0, c"IOService".as_ptr(), &raw mut parent)
        };
        if code != 0 {
            return Err(io_error("find optical drive", IO_NOT_FOUND));
        }
        entry =
            IoObject::new(parent).ok_or_else(|| io_error("find optical drive", IO_NOT_FOUND))?;
    }
}

#[derive(Debug, Default)]
struct ArbitrationResult {
    done: AtomicBool,
    status: AtomicI32,
}

unsafe extern "C" fn arbitration_done(
    _disk: sys::DADiskRef,
    dissenter: sys::DADissenterRef,
    context: *mut c_void,
) {
    // SAFETY: context owns one Arc reference. The callback consumes it once,
    // including if it arrives after the opening operation timed out.
    let result = unsafe { Arc::from_raw(context.cast::<ArbitrationResult>()) };
    let status = if dissenter.is_null() {
        sys::kDAReturnSuccess
    } else {
        unsafe { sys::DADissenterGetStatus(dissenter) }
    };
    result.status.store(status, Ordering::Relaxed);
    result.done.store(true, Ordering::Release);
}

unsafe extern "C" fn keep_claim(
    _disk: sys::DADiskRef,
    _context: *mut c_void,
) -> sys::DADissenterRef {
    // SAFETY: The caller owns the returned dissenter. This callback blocks
    // another process from taking the claim while the transport is open.
    unsafe {
        let reason = CfObject::string(c"dvd-p4 host is reading this disc").ok();
        sys::DADissenterCreate(
            sys::kCFAllocatorDefault,
            sys::kDAReturnBusy,
            reason.as_ref().map_or(ptr::null(), |value| value.0.cast()),
        )
    }
}

fn wait_arbitration(result: &ArbitrationResult) -> u32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !result.done.load(Ordering::Acquire) && Instant::now() < deadline {
        // SAFETY: The session is scheduled on this thread's current run loop.
        unsafe { sys::CFRunLoopRunInMode(sys::kCFRunLoopDefaultMode, 0.1, 1) };
    }
    if result.done.load(Ordering::Acquire) {
        result.status.load(Ordering::Relaxed).cast_unsigned()
    } else {
        IO_TIMEOUT
    }
}

/// One owned Apple MMC/SCSI connection.
#[derive(Debug)]
pub(crate) struct NativeDevice {
    plugin: *mut *mut sys::IOCFPlugInInterface,
    mmc: *mut *mut sys::MMCDeviceInterface,
    scsi: *mut *mut sys::SCSITaskDeviceInterface,
    session: sys::DASessionRef,
    disk: sys::DADiskRef,
    run_loop: sys::CFRunLoopRef,
    scheduled: bool,
    claimed: bool,
    exclusive: bool,
}

impl NativeDevice {
    fn empty() -> Self {
        Self {
            plugin: ptr::null_mut(),
            mmc: ptr::null_mut(),
            scsi: ptr::null_mut(),
            session: ptr::null_mut(),
            disk: ptr::null_mut(),
            run_loop: ptr::null_mut(),
            scheduled: false,
            claimed: false,
            exclusive: false,
        }
    }

    pub(crate) fn open(name: &CStr) -> Result<Self, MacScsiError> {
        let service = dvd_service(name)?;
        let mut device = Self::empty();
        let mut score = 0;
        // SAFETY: service is live. The UUIDs are process-lifetime constants;
        // the output is written by IOKit and owned by device after success.
        let code = unsafe {
            sys::IOCreatePlugInInterfaceForService(
                service.0,
                uuid(MMC_CLIENT_UUID),
                uuid(PLUGIN_INTERFACE_UUID),
                &raw mut device.plugin,
                &raw mut score,
            )
        };
        if code != 0 {
            return Err(io_error("open", code.cast_unsigned()));
        }
        if device.plugin.is_null() {
            return Err(io_error("open", IO_UNSUPPORTED));
        }
        // SAFETY: plugin is a live COM-style interface. QueryInterface writes
        // one owned MMC interface reference into device.mmc.
        let query = unsafe { (**device.plugin).QueryInterface }
            .ok_or_else(|| io_error("open", IO_UNSUPPORTED))?;
        let iid = unsafe { sys::CFUUIDGetUUIDBytes(uuid(MMC_INTERFACE_UUID)) };
        let result = unsafe { query(device.plugin.cast(), iid, (&raw mut device.mmc).cast()) };
        if result != 0 || device.mmc.is_null() {
            return Err(io_error("open", IO_UNSUPPORTED));
        }
        // SAFETY: mmc is live and returns another owned interface reference.
        let get_scsi = unsafe { (**device.mmc).GetSCSITaskDeviceInterface }
            .ok_or_else(|| io_error("open", IO_UNSUPPORTED))?;
        device.scsi = unsafe { get_scsi(device.mmc.cast()) };
        if device.scsi.is_null() {
            return Err(io_error("open", IO_UNSUPPORTED));
        }
        device.claim_and_unmount(name)?;
        // SAFETY: scsi is live. The successful call grants exclusive task access.
        let obtain = unsafe { (**device.scsi).ObtainExclusiveAccess }
            .ok_or_else(|| io_error("open", IO_UNSUPPORTED))?;
        let code = unsafe { obtain(device.scsi.cast()) };
        if code != 0 {
            return Err(io_error("open", code.cast_unsigned()));
        }
        device.exclusive = true;
        Ok(device)
    }

    fn claim_and_unmount(&mut self, name: &CStr) -> Result<(), MacScsiError> {
        // SAFETY: CoreFoundation and Disk Arbitration return owned references.
        self.session = unsafe { sys::DASessionCreate(sys::kCFAllocatorDefault) };
        if self.session.is_null() {
            return Err(io_error("claim disc", IO_NO_RESOURCES));
        }
        self.disk = unsafe {
            sys::DADiskCreateFromBSDName(sys::kCFAllocatorDefault, self.session, name.as_ptr())
        };
        if self.disk.is_null() {
            return Err(io_error("claim disc", IO_NOT_FOUND));
        }
        self.run_loop = unsafe { sys::CFRunLoopGetCurrent() };
        if self.run_loop.is_null() {
            return Err(io_error("claim disc", IO_NO_RESOURCES));
        }
        unsafe { sys::CFRetain(self.run_loop.cast()) };
        // SAFETY: session and retained run loop stay live until Drop.
        unsafe {
            sys::DASessionScheduleWithRunLoop(
                self.session,
                self.run_loop,
                sys::kCFRunLoopDefaultMode,
            );
        }
        self.scheduled = true;
        let claim_result = Arc::new(ArbitrationResult::default());
        let claim_context = Arc::into_raw(Arc::clone(&claim_result)).cast_mut().cast();
        unsafe {
            sys::DADiskClaim(
                self.disk,
                sys::kDADiskClaimOptionDefault,
                Some(keep_claim),
                ptr::null_mut(),
                Some(arbitration_done),
                claim_context,
            );
        }
        let code = wait_arbitration(&claim_result);
        if code != 0 {
            return Err(io_error("claim disc", code));
        }
        self.claimed = true;
        let unmount_result = Arc::new(ArbitrationResult::default());
        let unmount_context = Arc::into_raw(Arc::clone(&unmount_result)).cast_mut().cast();
        unsafe {
            sys::DADiskUnmount(
                self.disk,
                sys::kDADiskUnmountOptionWhole,
                Some(arbitration_done),
                unmount_context,
            );
        }
        let code = wait_arbitration(&unmount_result);
        if code != 0 && code != sys::kDAReturnNotMounted.cast_unsigned() {
            return Err(io_error("unmount disc", code));
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn execute(
        &mut self,
        cdb: &[u8],
        direction: u8,
        data: &mut [u8],
        timeout_ms: u32,
    ) -> Result<RawCompletion, MacScsiError> {
        // SAFETY: exclusive SCSI access stays live for &mut self. Each task
        // has one reference, released by Task when this call ends.
        let create = unsafe { (**self.scsi).CreateSCSITask }
            .ok_or_else(|| io_error("execute", IO_UNSUPPORTED))?;
        let task = Task(unsafe { create(self.scsi.cast()) });
        if task.0.is_null() {
            return Err(io_error("execute", IO_NO_MEMORY));
        }
        let mut buffer = vec![0_u8; data.len()];
        if direction == 2 {
            buffer.copy_from_slice(data);
        }
        let cdb_len = u8::try_from(cdb.len())
            .map_err(|_| MacScsiError::InvalidRequest("CDB length exceeds one byte"))?;
        let mut code = unsafe {
            (**task.0)
                .SetTaskAttribute
                .ok_or_else(|| io_error("execute", IO_UNSUPPORTED))?(task.0.cast(), 0)
        };
        if code == 0 {
            code = unsafe {
                (**task.0)
                    .SetCommandDescriptorBlock
                    .ok_or_else(|| io_error("execute", IO_UNSUPPORTED))?(
                    task.0.cast(),
                    cdb.as_ptr().cast_mut(),
                    cdb_len,
                )
            };
        }
        if code == 0 {
            code = unsafe {
                (**task.0)
                    .SetTimeoutDuration
                    .ok_or_else(|| io_error("execute", IO_UNSUPPORTED))?(
                    task.0.cast(), timeout_ms
                )
            };
        }
        if code == 0 {
            let mut segment = sys::SCSITaskSGElement {
                address: buffer.as_mut_ptr() as usize as sys::IOVirtualAddress,
                length: data.len() as sys::IOByteCount,
            };
            let (segment_ptr, entries) = if data.is_empty() {
                (ptr::null_mut(), 0)
            } else {
                (&raw mut segment, 1)
            };
            let transfer_direction = match direction {
                1 => 2, // From target to initiator.
                2 => 1, // From initiator to target.
                _ => 0,
            };
            code = unsafe {
                (**task.0)
                    .SetScatterGatherEntries
                    .ok_or_else(|| io_error("execute", IO_UNSUPPORTED))?(
                    task.0.cast(),
                    segment_ptr,
                    entries,
                    data.len() as u64,
                    transfer_direction,
                )
            };
        }
        if code != 0 {
            return Err(io_error("execute", code.cast_unsigned()));
        }
        let mut sense = MaybeUninit::<sys::SCSI_Sense_Data>::zeroed();
        let mut status: sys::SCSITaskStatus = 0;
        let mut transferred = 0_u64;
        // SAFETY: the task is configured, the buffer and output pointers stay
        // live through the synchronous call, and sense starts fully zeroed.
        code = unsafe {
            (**task.0)
                .ExecuteTaskSync
                .ok_or_else(|| io_error("execute", IO_UNSUPPORTED))?(
                task.0.cast(),
                sense.as_mut_ptr(),
                &raw mut status,
                &raw mut transferred,
            )
        };
        if code != 0 {
            return Err(io_error("execute", code.cast_unsigned()));
        }
        let mut response: sys::SCSIServiceResponse = 0;
        // SAFETY: the task is live and response is writable.
        code = unsafe {
            (**task.0)
                .GetSCSIServiceResponse
                .ok_or_else(|| io_error("execute", IO_UNSUPPORTED))?(
                task.0.cast(),
                &raw mut response,
            )
        };
        if code != 0 {
            return Err(io_error("execute", code.cast_unsigned()));
        }
        if transferred > data.len() as u64 {
            return Err(MacScsiError::InvalidCompletion(
                "transfer count exceeds request",
            ));
        }
        if direction == 1 {
            let transferred = usize::try_from(transferred).map_err(|_| {
                MacScsiError::InvalidCompletion("transfer count exceeds host address space")
            })?;
            data[..transferred].copy_from_slice(&buffer[..transferred]);
        }
        let mut sense_bytes = [0_u8; 18];
        let sense_len = if status == CHECK_CONDITION {
            // SAFETY: zeroed sense is initialized even if the SDK wrote only
            // a prefix, and the SDK's fixed-format record is 18 bytes.
            let sense = unsafe { sense.assume_init() };
            let bytes = unsafe {
                std::slice::from_raw_parts((&raw const sense).cast::<u8>(), sense_bytes.len())
            };
            let len = (8 + usize::from(sense.ADDITIONAL_SENSE_LENGTH)).min(bytes.len());
            sense_bytes[..len].copy_from_slice(&bytes[..len]);
            len
        } else {
            0
        };
        Ok(RawCompletion {
            task_status: status,
            service_response: response,
            transferred,
            sense: sense_bytes,
            sense_len,
        })
    }
}

impl Drop for NativeDevice {
    fn drop(&mut self) {
        // SAFETY: Every non-null field owns one reference. Flags record calls
        // that completed. The release order matches the Apple API lifetimes.
        unsafe {
            if self.exclusive
                && let Some(release) = (**self.scsi).ReleaseExclusiveAccess
            {
                release(self.scsi.cast());
            }
            if self.claimed {
                sys::DADiskUnclaim(self.disk);
            }
            if self.scheduled {
                sys::DASessionUnscheduleFromRunLoop(
                    self.session,
                    self.run_loop,
                    sys::kCFRunLoopDefaultMode,
                );
            }
            if !self.run_loop.is_null() {
                sys::CFRelease(self.run_loop.cast());
            }
            if !self.disk.is_null() {
                sys::CFRelease(self.disk.cast());
            }
            if !self.session.is_null() {
                sys::CFRelease(self.session.cast());
            }
            if !self.scsi.is_null()
                && let Some(release) = (**self.scsi).Release
            {
                release(self.scsi.cast());
            }
            if !self.mmc.is_null()
                && let Some(release) = (**self.mmc).Release
            {
                release(self.mmc.cast());
            }
            if !self.plugin.is_null() {
                sys::IODestroyPlugInInterface(self.plugin);
            }
        }
    }
}

struct Task(*mut *mut sys::SCSITaskInterface);

impl Drop for Task {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this wrapper owns one task interface reference.
            unsafe {
                if let Some(release) = (**self.0).Release {
                    release(self.0.cast());
                }
            }
        }
    }
}

pub(crate) struct RawCompletion {
    pub task_status: u32,
    pub service_response: u32,
    pub transferred: u64,
    pub sense: [u8; 18],
    pub sense_len: usize,
}

// The host moves this owned connection to one worker. Commands require &mut
// self, and the connection is released only after that worker drops it.
unsafe impl Send for NativeDevice {}

#[cfg(test)]
mod tests {
    use super::CfObject;
    use std::ptr;

    #[test]
    fn missing_cf_property_has_no_object_to_release() {
        assert!(CfObject::new(ptr::null()).is_none());
    }
}
