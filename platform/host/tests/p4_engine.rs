//! Execute the P4 pipeline on the host with scalar kernels and host storage.
//! The test uses no board, USB connection, display, or audio device.
#![allow(unexpected_cfgs)]

extern crate self as esp_idf_svc;

mod sys {
    pub const SOC_EXTRAM_LOW: u32 = 0;
    pub const SOC_EXTRAM_HIGH: u32 = 0;
}

mod async_log {
    pub fn dropped() -> u32 {
        0
    }
    pub fn peak_pending() -> u32 {
        0
    }
}

mod memory {
    pub fn sample(_: &str) {}
    pub fn minimums() -> (usize, usize) {
        (0, 0)
    }
}

mod frame_headroom {
    use dvd_p4_mpeg2::{DecodeProfileStage, DecodeProfiler};

    #[derive(Default)]
    pub struct FrameHeadroomProfiler;

    #[allow(clippy::unused_self)]
    impl FrameHeadroomProfiler {
        pub fn decode_call_started(&mut self) {}
        pub fn decode_call_ended(&mut self) {}
        pub fn drain(&mut self) -> Summary {
            Summary::default()
        }
    }

    impl DecodeProfiler for FrameHeadroomProfiler {
        fn begin(&mut self, _: DecodeProfileStage) {}
        fn end(&mut self, _: DecodeProfileStage) {}
    }

    #[derive(Default)]
    pub struct Summary {
        pub frames: u32,
        pub total_step_us: u64,
        pub total_work_us: u64,
        pub span_over: [u32; 3],
        pub work_over: [u32; 3],
        pub span_max_excess_us: [u32; 3],
        pub work_max_excess_us: [u32; 3],
        pub min_span_head_us: i32,
        pub min_span_head_cycles: i32,
        pub min_work_head_us: i32,
        pub worst_work_source: u64,
    }
}

mod parallel_slices {
    use crate::psram::PsramBuffer;
    use dvd_p4_frame_pool::PooledFrame;
    use dvd_p4_mpeg2::{
        FrameLayout, ParallelSliceError, ParallelSliceJob, ParallelSliceResult, ParallelSliceWorker,
    };

    pub struct ReusableSliceWorker;
    impl ReusableSliceWorker {
        pub fn try_new(_: Option<&'static [bool]>) -> Result<Self, &'static str> {
            Err("host uses serial slice decoding")
        }
    }
    impl ParallelSliceWorker<PooledFrame<PsramBuffer>> for ReusableSliceWorker {
        fn submit(
            &mut self,
            _: ParallelSliceJob<PooledFrame<PsramBuffer>>,
            _: &[u8],
        ) -> Result<(), ParallelSliceError> {
            Err(ParallelSliceError::Unavailable)
        }
        fn finish(
            &mut self,
            _: &mut [u8],
            _: FrameLayout,
            _: u16,
        ) -> Result<ParallelSliceResult, ParallelSliceError> {
            Err(ParallelSliceError::Unavailable)
        }
        fn reset(&mut self) {}
    }
}

mod idct_pie {
    pub use dvd_p4_mpeg2::ScalarQ15InverseDct as PieQ15InverseDct;
}
mod motion_pie {
    pub use dvd_p4_mpeg2::ScalarMotionCompensation as PieMotionCompensation;
}
mod quant_pie {
    pub use dvd_p4_mpeg2::ScalarInverseQuantization as PieInverseQuantization;
}
mod psram {
    pub struct PsramBox<T>(Box<T>);
    impl<T> PsramBox<T> {
        // Match the platform's fallible PSRAM constructor.
        #[allow(clippy::unnecessary_wraps)]
        pub fn try_new(value: T) -> Result<Self, std::io::Error> {
            Ok(Self(Box::new(value)))
        }
        pub fn into_inner(self) -> T {
            *self.0
        }
    }
    impl<T> std::ops::Deref for PsramBox<T> {
        type Target = T;
        fn deref(&self) -> &T {
            &self.0
        }
    }
    impl<T> std::ops::DerefMut for PsramBox<T> {
        fn deref_mut(&mut self) -> &mut T {
            &mut self.0
        }
    }
    pub struct PsramArray<T> {
        values: Vec<T>,
        capacity: usize,
    }
    impl<T> PsramArray<T> {
        pub fn try_allocate(capacity: usize) -> Result<Self, std::collections::TryReserveError> {
            let mut values = Vec::new();
            values.try_reserve_exact(capacity)?;
            Ok(Self { values, capacity })
        }
        pub fn push(&mut self, value: T) -> Result<(), T> {
            if self.values.len() == self.capacity {
                return Err(value);
            }
            self.values.push(value);
            Ok(())
        }
        pub fn clear(&mut self) {
            self.values.clear();
        }
    }
    impl<T> AsRef<[T]> for PsramArray<T> {
        fn as_ref(&self) -> &[T] {
            &self.values
        }
    }
    impl<T> AsMut<[T]> for PsramArray<T> {
        fn as_mut(&mut self) -> &mut [T] {
            &mut self.values
        }
    }

    pub struct PsramCaptionDecoder(Box<dvd_p4_cea608::Decoder>);
    impl PsramCaptionDecoder {
        #[allow(clippy::unnecessary_wraps)]
        pub fn try_allocate() -> std::io::Result<Self> {
            Ok(Self(Box::default()))
        }
    }
    impl std::ops::Deref for PsramCaptionDecoder {
        type Target = dvd_p4_cea608::Decoder;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl std::ops::DerefMut for PsramCaptionDecoder {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }
    pub struct PsramCaptionScreens(dvd_p4_playback::captions::CaptionScreens);
    impl PsramCaptionScreens {
        pub fn try_snapshot(decoder: &dvd_p4_cea608::Decoder) -> std::io::Result<Self> {
            dvd_p4_playback::captions::snapshot(decoder).map(Self)
        }
    }
    impl std::ops::Deref for PsramCaptionScreens {
        type Target = [dvd_p4_cea608::Screen; 4];
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    pub struct Ac3Workspace(Box<dvd_p4_ac3::Workspace>);
    #[allow(clippy::unnecessary_wraps)]
    impl Ac3Workspace {
        pub fn try_allocate() -> Result<Self, std::collections::TryReserveError> {
            Ok(Self(Box::default()))
        }
    }
    impl std::ops::Deref for Ac3Workspace {
        type Target = dvd_p4_ac3::Workspace;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl std::ops::DerefMut for Ac3Workspace {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }

    use dvd_p4_frame_pool::FrameBufferFactory;
    use std::collections::TryReserveError;
    pub struct PsramBuffer(Vec<u8>);
    impl PsramBuffer {
        pub fn try_allocate(len: usize) -> Result<Self, TryReserveError> {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(len)?;
            bytes.resize(len, 0);
            Ok(Self(bytes))
        }
    }
    impl AsRef<[u8]> for PsramBuffer {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }
    impl AsMut<[u8]> for PsramBuffer {
        fn as_mut(&mut self) -> &mut [u8] {
            &mut self.0
        }
    }
    pub struct PsramF32Buffer(Vec<f32>);
    impl PsramF32Buffer {
        pub fn try_allocate(len: usize) -> Result<Self, TryReserveError> {
            let mut samples = Vec::new();
            samples.try_reserve_exact(len)?;
            samples.resize(len, 0.0);
            Ok(Self(samples))
        }
    }
    impl AsMut<[f32]> for PsramF32Buffer {
        fn as_mut(&mut self) -> &mut [f32] {
            &mut self.0
        }
    }

    pub struct PsramDtsCoded(Box<dvd_p4_dts::CodedSubframe>);
    impl PsramDtsCoded {
        #[allow(clippy::unnecessary_wraps)] // Match the fallible P4 storage API.
        pub fn try_allocate() -> std::io::Result<Self> {
            Ok(Self(Box::new(dvd_p4_dts::CodedSubframe::empty())))
        }
    }
    impl std::ops::Deref for PsramDtsCoded {
        type Target = dvd_p4_dts::CodedSubframe;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl std::ops::DerefMut for PsramDtsCoded {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }

    pub struct PsramDtsSynthesis(Box<dvd_p4_dts::Synthesis>);
    impl PsramDtsSynthesis {
        #[allow(clippy::unnecessary_wraps)] // Match the fallible P4 storage API.
        pub fn try_allocate() -> std::io::Result<Self> {
            Ok(Self(Box::new(dvd_p4_dts::Synthesis::new())))
        }
    }
    impl std::ops::Deref for PsramDtsSynthesis {
        type Target = dvd_p4_dts::Synthesis;
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }
    impl std::ops::DerefMut for PsramDtsSynthesis {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.0
        }
    }
    #[derive(Clone, Copy)]
    pub struct PsramFrameFactory;
    impl FrameBufferFactory for PsramFrameFactory {
        type Buffer = PsramBuffer;
        type Error = TryReserveError;
        fn try_allocate(&mut self, len: usize) -> Result<Self::Buffer, Self::Error> {
            PsramBuffer::try_allocate(len)
        }
    }
}

// Keep the ESP module's lint policy when compiling it in the host test crate.
// The scalar test quantizer is a unit type; the P4 quantizer owns scratch data.
#[allow(
    dead_code,
    clippy::pedantic,
    clippy::default_constructed_unit_structs,
    clippy::while_let_loop
)]
#[path = "../../esp32p4/src/playback_engine.rs"]
mod playback_engine;

// The production adapter is compiled here; opening a real USB device is an error.
#[allow(
    dead_code,
    clippy::unnecessary_wraps,
    clippy::unused_self,
    clippy::trivially_copy_pass_by_ref
)]
mod usb_cdc {
    use std::io::{self, Read, Write};
    #[derive(Clone, Copy)]
    pub struct UsbCdc;
    impl UsbCdc {
        pub fn try_read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("board access")
        }
        pub fn wait_readable_tick(&self) {
            panic!("board access")
        }
        pub fn install() -> io::Result<Self> {
            panic!("board access is forbidden in host tests")
        }
        pub fn wait_connected(&self) {
            panic!("board access")
        }
        pub fn wait_session_end(&self) {
            panic!("board access")
        }
        pub fn wait_session_end_for(&self, _: std::time::Duration) {
            panic!("board access")
        }
        pub fn discard_input(&self) -> io::Result<usize> {
            panic!("board access")
        }
        pub fn discard_output(&self) {
            panic!("board access")
        }
        pub fn drain_output(&self, _: u32) -> bool {
            panic!("board access")
        }
        pub fn stall_millis() -> u32 {
            0
        }
    }
    impl Read for UsbCdc {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            panic!("board access")
        }
    }
    impl Write for UsbCdc {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("board access")
        }
        fn flush(&mut self) -> io::Result<()> {
            panic!("board access")
        }
    }
}

#[allow(dead_code, clippy::pedantic)]
#[path = "../../esp32p4/src/playback_proxy.rs"]
mod playback_proxy;
