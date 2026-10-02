# macOS optical drive transport

This crate sends MMC commands to an optical drive through Apple IOKit. It
selects a whole disk device such as `/dev/disk4`. It does not claim the USB
interface from the Apple mass-storage driver.

The Rust API implements `MmcTransport`. The macOS module owns the Disk
Arbitration claim, the IOKit plugin, the exclusive SCSI task interface, and
each command buffer. It unmounts the selected disc when it opens the drive.
It uses `IOBSDNameMatching` to find the disk and its `IODVDServices` parent.
It uses `SCSITaskDeviceInterface` and `SCSITaskInterface` for synchronous
commands. Bindgen reads the installed macOS SDK at build time. Rust owns the
framework references and confines raw pointer calls to `src/native.rs`.

Run these commands from the repository root after disc writing is complete:

```sh
diskutil list
cargo run --release -p dvd-p4-host -- probe drive /dev/disk4
cargo run --release -p dvd-p4-host -- play
cargo run --release -p dvd-p4-host -- play /dev/disk4
```

Replace `disk4` with the optical drive that `diskutil list` reports. Bare
`play` selects the drive when one optical drive is present. The
transport needs exclusive access. Do not open the drive during a burn. The
transport releases its claim and SCSI access when it closes. If DVD Player
opens automatically, close it before the host command. In macOS System
Settings > CDs & DVDs, "When you insert a video DVD" controls this action.

API sources: Apple macOS SDK `IOKit/scsi/SCSITaskLib.h`,
`IOKit/scsi/SCSITask.h`, `IOKit/IOKitLib.h`, and
`DiskArbitration/DiskArbitration.h`; Apple Developer
Documentation for [MMCDeviceInterface](https://developer.apple.com/documentation/iokit/mmcdeviceinterface),
[SCSITaskDeviceInterface](https://developer.apple.com/documentation/iokit/scsitaskdeviceinterface),
and [SCSITaskInterface](https://developer.apple.com/documentation/iokit/scsitaskinterface),
and the [Disk Arbitration Programming Guide](https://developer.apple.com/library/archive/documentation/DriversKernelHardware/Conceptual/DiskArbitrationProgGuide/Introduction/Introduction.html).

Building this crate on macOS needs the Apple SDK, `xcrun`, and `libclang`.
