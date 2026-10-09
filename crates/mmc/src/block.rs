use dvd_p4_media_io::{BlockDevice, DVD_SECTOR_SIZE};

use crate::{
    DataDirection, InquiryData, MmcCompletion, MmcRequest, MmcTransport, ReadCapacity, commands,
};

const COMMAND_TIMEOUT_MS: u32 = 10_000;
const READ_TIMEOUT_MS: u32 = 30_000;
const INQUIRY_LEN: usize = 36;
const CAPACITY_LEN: usize = 8;
// Linux usb-storage caps one bulk-only transfer at 240 sectors (120 KiB).
const MAX_READ_BLOCKS: usize = 32;
const DVD_SECTOR_BYTES: usize = 2_048;
const UNIT_ATTENTION_KEY: u8 = 0x06;

/// Compact command failure retained by the block-device adapter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MmcCommandFailure {
    /// Raw SCSI status byte.
    pub scsi_status: u8,
    /// Raw backend transport or host status, or zero.
    pub host_status: u16,
    /// Raw backend driver status, or zero.
    pub driver_status: u16,
    /// Untransferred byte count.
    pub residual: u32,
    /// Total raw sense length returned by the transport.
    pub sense_len: u8,
    /// Fixed-format sense key, when available.
    pub sense_key: Option<u8>,
    /// Additional sense code, when available.
    pub asc: Option<u8>,
    /// Additional sense code qualifier, when available.
    pub ascq: Option<u8>,
}

impl From<MmcCompletion> for MmcCommandFailure {
    fn from(completion: MmcCompletion) -> Self {
        let additional = completion.sense.additional_sense();
        Self {
            scsi_status: completion.scsi_status,
            host_status: completion.host_status,
            driver_status: completion.driver_status,
            residual: completion.residual,
            sense_len: completion.sense.len(),
            sense_key: completion.sense.sense_key(),
            asc: additional.map(|v| v.0),
            ascq: additional.map(|v| v.1),
        }
    }
}

/// Failure while probing or reading a DVD-sized MMC device.
#[derive(Debug, Eq, PartialEq)]
pub enum MmcDeviceError<E> {
    /// Backend failed before returning a command completion.
    Transport(E),
    /// A command completed with a non-success status.
    Command(MmcCommandFailure),
    /// A successful command reported untransferred bytes.
    ShortTransfer {
        /// Requested byte count.
        expected: u32,
        /// Untransferred byte count.
        residual: u32,
    },
    /// Standard INQUIRY response was malformed.
    InvalidInquiry,
    /// Device is not an MMC optical drive (peripheral device type 5).
    NotOpticalDrive {
        /// Reported peripheral device type.
        peripheral_device_type: u8,
    },
    /// MMC drive did not identify its media as removable.
    NotRemovable,
    /// READ CAPACITY response was malformed.
    InvalidCapacity,
    /// Drive did not report 2048-byte logical blocks.
    InvalidBlockSize {
        /// Reported logical block size.
        actual: u32,
    },
    /// Destination length is not a whole number of logical blocks.
    UnalignedBuffer {
        /// Destination length in bytes.
        len: usize,
    },
    /// Requested range is outside the probed medium or the 32-bit MMC LBA space.
    OutOfRange,
    /// CSS response is malformed.
    CssResponse,
    /// Drive authentication did not succeed.
    CssAuthentication,
    /// Drive or disc region prevents key access.
    CssRegion,
    /// Content uses an unsupported protection mode.
    CssProtection,
    /// No supplied disc key or player key can unlock the disc.
    CssDiscKey,
    /// Sector-key validation or coverage failure.
    CssKey(dvd_p4_css::KeyError),
}

/// A probed optical drive exposed as checked 2048-byte logical blocks.
pub struct DvdMmcDevice<T> {
    transport: T,
    block_count: u64,
    css_keys: dvd_p4_css::KeyCache<64>,
    acquired_keys: dvd_p4_css::KeyCache<64>,
    disc_key: Option<dvd_p4_css::Key>,
    disc_key_verified: bool,
    player_key: Option<dvd_p4_css::Key>,
    css_scope: Option<CssScope>,
    scoped_keys: [Option<dvd_p4_css::Key>; 100],
}

/// Disc-specific CSS state retained by a platform between device borrows.
/// Reuse requires the same transport generation and medium capacity.
/// Keys are private and omitted from diagnostics.
pub struct CssState {
    block_count: u64,
    css_keys: dvd_p4_css::KeyCache<64>,
    acquired_keys: dvd_p4_css::KeyCache<64>,
    disc_key: Option<dvd_p4_css::Key>,
    disc_key_verified: bool,
    player_key: Option<dvd_p4_css::Key>,
    css_scope: Option<CssScope>,
    scoped_keys: [Option<dvd_p4_css::Key>; 100],
}

impl core::fmt::Debug for CssState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CssState")
            .field("generation", &self.css_keys.generation())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy)]
struct CssScope {
    id: u8,
    ranges: [Option<(u64, u64)>; 9],
}

impl<T> core::fmt::Debug for DvdMmcDevice<T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DvdMmcDevice")
            .field("block_count", &self.block_count)
            .field("css_generation", &self.css_keys.generation())
            .finish_non_exhaustive()
    }
}

impl<T: MmcTransport> DvdMmcDevice<T> {
    /// Identifies the drive, clears bounded unit-attention reports, and reads
    /// the current medium capacity.
    ///
    /// # Errors
    ///
    /// Returns a typed transport, command, response, or geometry failure.
    pub fn probe(mut transport: T) -> Result<Self, MmcDeviceError<T::Error>> {
        let mut inquiry_bytes = [0; INQUIRY_LEN];
        execute_exact(
            &mut transport,
            MmcRequest::new(
                commands::inquiry(),
                DataDirection::FromDrive,
                36,
                COMMAND_TIMEOUT_MS,
            ),
            &mut inquiry_bytes,
        )?;
        let inquiry =
            InquiryData::parse(&inquiry_bytes).map_err(|_| MmcDeviceError::InvalidInquiry)?;
        if inquiry.peripheral_device_type != 5 {
            return Err(MmcDeviceError::NotOpticalDrive {
                peripheral_device_type: inquiry.peripheral_device_type,
            });
        }
        if !inquiry.removable {
            return Err(MmcDeviceError::NotRemovable);
        }

        clear_unit_attention(&mut transport)?;

        let mut capacity_bytes = [0; CAPACITY_LEN];
        execute_exact(
            &mut transport,
            MmcRequest::new(
                commands::read_capacity(),
                DataDirection::FromDrive,
                8,
                COMMAND_TIMEOUT_MS,
            ),
            &mut capacity_bytes,
        )?;
        let capacity =
            ReadCapacity::parse(&capacity_bytes).map_err(|_| MmcDeviceError::InvalidCapacity)?;
        if capacity.block_size != DVD_SECTOR_SIZE {
            return Err(MmcDeviceError::InvalidBlockSize {
                actual: capacity.block_size,
            });
        }

        let generation = transport.css_media_generation();
        Ok(Self {
            transport,
            block_count: capacity.block_count,
            css_keys: dvd_p4_css::KeyCache::new(generation),
            acquired_keys: dvd_p4_css::KeyCache::new(generation),
            disc_key: None,
            disc_key_verified: false,
            player_key: None,
            css_scope: None,
            scoped_keys: [None; 100],
        })
    }

    /// Supplies title keys, a clear disc key, or one player key.
    /// Range syntax: `START-END:KEY`, comma separated, end exclusive.
    /// Keys use ten hexadecimal digits in cipher byte order.
    /// # Errors
    /// Rejects invalid keys, empty or overlapping ranges, and excess ranges.
    pub fn configure_css(
        &mut self,
        ranges: &str,
        disc: Option<&str>,
        player: Option<&str>,
    ) -> Result<(), dvd_p4_css::KeyError> {
        let disc_key = disc.map(dvd_p4_css::parse_key).transpose()?;
        let player_key = player.map(dvd_p4_css::parse_key).transpose()?;
        self.css_keys.supply(ranges)?;
        self.disc_key = disc_key;
        self.disc_key_verified = false;
        self.acquired_keys.invalidate(self.css_keys.generation());
        self.css_scope = None;
        self.scoped_keys.fill(None);
        self.player_key = player_key;
        Ok(())
    }

    /// Invalidates all disc-specific keys after a media change or drive reset.
    /// Supplied player credentials remain available for a new authentication.
    pub fn invalidate_css(&mut self, generation: u64) {
        self.css_keys.invalidate(generation);
        self.acquired_keys.invalidate(generation);
        self.disc_key = None;
        self.disc_key_verified = false;
        self.css_scope = None;
        self.scoped_keys.fill(None);
    }

    /// Registers exact VOB extents for VMG (0) or a VTS (1–99).
    /// The DVD caller establishes key scope; unregistered sectors retain
    /// individual acquisition. Ranges end exclusively. No key is printed.
    /// Sources: CSS Study §2.11; `docs/CSS.md`.
    /// # Errors
    /// Rejects invalid scope IDs, empty, overlapping, excess, or out-of-disc ranges.
    pub fn set_css_scope(
        &mut self,
        id: u8,
        ranges: &[(u64, u64)],
    ) -> Result<(), dvd_p4_css::KeyError> {
        use dvd_p4_css::KeyError;
        let generation = self.transport.css_media_generation();
        if generation != self.css_keys.generation() {
            self.invalidate_css(generation);
        }
        if id > 99 || ranges.is_empty() || ranges.len() > 9 {
            return Err(KeyError::Range);
        }
        let mut scope = CssScope {
            id,
            ranges: [None; 9],
        };
        for (index, &(start, end)) in ranges.iter().enumerate() {
            if start >= end
                || end > self.block_count
                || ranges[..index].iter().any(|&(a, b)| start < b && a < end)
            {
                return Err(KeyError::Range);
            }
            scope.ranges[index] = Some((start, end));
        }
        self.css_scope = Some(scope);
        Ok(())
    }

    fn scope_at(&self, address: u64) -> Option<usize> {
        self.css_scope
            .filter(|scope| {
                scope
                    .ranges
                    .iter()
                    .flatten()
                    .any(|&(start, end)| start <= address && address < end)
            })
            .map(|scope| usize::from(scope.id))
    }

    fn acquire_css(
        &mut self,
        lba: Option<u32>,
    ) -> Result<Option<dvd_p4_css::Key>, MmcDeviceError<T::Error>> {
        let supplied = self.disc_key;
        let player = self.player_key;
        let nonce = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        let result = (|| {
            let disc = if self.disc_key_verified {
                supplied
            } else {
                crate::css::with_session(&mut self.transport, &nonce, |_, _, _, block| {
                    let verification: dvd_p4_css::Key = block[..5]
                        .try_into()
                        .map_err(|_| MmcDeviceError::CssResponse)?;
                    Ok(supplied
                        .filter(|key| dvd_p4_css::decrypt_disc_key(*key, verification) == *key)
                        .or_else(|| player.and_then(|p| dvd_p4_css::unlock_disc_key(block, &[p]))))
                })?
            };
            let title = lba
                .map(|address| {
                    crate::css::with_title_session(
                        &mut self.transport,
                        &nonce,
                        disc.ok_or(MmcDeviceError::CssDiscKey)?,
                        address,
                    )
                })
                .transpose()?;
            Ok((disc, title))
        })();
        let (disc, title) = match result {
            Ok(value) => value,
            Err(error) => {
                self.invalidate_css(self.transport.css_media_generation());
                return Err(error);
            }
        };
        if self.transport.css_media_generation() != self.css_keys.generation() {
            self.invalidate_css(self.transport.css_media_generation());
            return Err(MmcDeviceError::CssAuthentication);
        }
        self.disc_key = disc;
        self.disc_key_verified = disc.is_some();
        Ok(title)
    }

    /// Checks an external READ completion and decrypts its sectors.
    /// A locked read permits one authentication attempt and one read retry.
    /// # Errors
    /// Rejects invalid ranges, command failures, short reads, and CSS errors.
    pub fn complete_read(
        &mut self,
        first_lba: u64,
        data: &mut [u8],
        completion: MmcCompletion,
    ) -> Result<(), MmcDeviceError<T::Error>> {
        let generation = self.transport.css_media_generation();
        if generation != self.css_keys.generation() {
            self.invalidate_css(generation);
        }
        if !data.len().is_multiple_of(DVD_SECTOR_BYTES) {
            return Err(MmcDeviceError::UnalignedBuffer { len: data.len() });
        }
        let blocks =
            u32::try_from(data.len() / DVD_SECTOR_BYTES).map_err(|_| MmcDeviceError::OutOfRange)?;
        let address = u32::try_from(first_lba).map_err(|_| MmcDeviceError::OutOfRange)?;
        let length = u32::try_from(data.len()).map_err(|_| MmcDeviceError::OutOfRange)?;
        if first_lba + u64::from(blocks) > self.block_count {
            return Err(MmcDeviceError::OutOfRange);
        }
        if let Err(error) = check_completion(&completion, length) {
            if matches!(&error, MmcDeviceError::Command(f) if f.asc == Some(0x6f) && f.ascq == Some(3))
            {
                self.acquire_css(None)?;
                let retry = execute_exact(
                    &mut self.transport,
                    MmcRequest::new(
                        commands::read_12(address, blocks),
                        DataDirection::FromDrive,
                        length,
                        READ_TIMEOUT_MS,
                    ),
                    data,
                );
                if let Err(error) = retry {
                    self.invalidate_css(self.transport.css_media_generation());
                    if matches!(&error, MmcDeviceError::Command(f) if f.asc == Some(0x6f) && f.ascq == Some(3))
                    {
                        return Err(MmcDeviceError::CssAuthentication);
                    }
                    return Err(error);
                }
            } else {
                if matches!(&error, MmcDeviceError::Command(f) if f.sense_key == Some(6) || f.host_status != 0 || f.driver_status != 0)
                {
                    self.invalidate_css(self.transport.css_media_generation());
                }
                return Err(error);
            }
        }
        self.descramble_blocks(first_lba, data)
    }

    /// Descrambles a successful external sector read before demuxing.
    /// Used by the platform's asynchronous MMC path after checking completion.
    /// # Errors
    /// Reports missing keys, authentication, region, or response errors.
    pub fn descramble_blocks(
        &mut self,
        first_lba: u64,
        data: &mut [u8],
    ) -> Result<(), MmcDeviceError<T::Error>> {
        let generation = self.transport.css_media_generation();
        if generation != self.css_keys.generation() {
            self.invalidate_css(generation);
        }
        if !data.len().is_multiple_of(2048) {
            return Err(MmcDeviceError::UnalignedBuffer { len: data.len() });
        }
        for (offset, sector) in data
            .as_chunks_mut::<DVD_SECTOR_BYTES>()
            .0
            .iter_mut()
            .enumerate()
        {
            let address = first_lba
                .checked_add(u64::try_from(offset).map_err(|_| MmcDeviceError::OutOfRange)?)
                .ok_or(MmcDeviceError::OutOfRange)?;
            if dvd_p4_css::is_scrambled(sector) {
                let scope = self.scope_at(address);
                let key = if let Some(key) = self
                    .css_keys
                    .key(address)
                    .or_else(|| scope.and_then(|id| self.scoped_keys[id]))
                    .or_else(|| self.acquired_keys.key(address))
                {
                    key
                } else {
                    let key = self
                        .acquire_css(Some(
                            u32::try_from(address).map_err(|_| MmcDeviceError::OutOfRange)?,
                        ))?
                        .ok_or(MmcDeviceError::CssDiscKey)?;
                    if let Some(id) = scope {
                        self.scoped_keys[id] = Some(key);
                    } else if self
                        .acquired_keys
                        .insert(dvd_p4_css::KeyRange {
                            start: address,
                            end: address + 1,
                            key,
                        })
                        .is_err()
                    {
                        self.acquired_keys.invalidate(generation);
                        self.acquired_keys
                            .insert(dvd_p4_css::KeyRange {
                                start: address,
                                end: address + 1,
                                key,
                            })
                            .map_err(MmcDeviceError::CssKey)?;
                    }
                    key
                };
                dvd_p4_css::descramble(sector, key);
            }
        }
        Ok(())
    }

    /// Restores state only for this medium generation and capacity.
    /// The caller must keep generation changes tied to disc changes and resets.
    #[must_use]
    pub fn restore_css_state(&mut self, state: CssState) -> bool {
        if state.css_keys.generation() != self.transport.css_media_generation()
            || state.block_count != self.block_count
        {
            return false;
        }
        self.css_keys = state.css_keys;
        self.acquired_keys = state.acquired_keys;
        self.disc_key = state.disc_key;
        self.disc_key_verified = state.disc_key_verified;
        self.player_key = state.player_key;
        self.css_scope = state.css_scope;
        self.scoped_keys = state.scoped_keys;
        true
    }

    /// Returns the transport and its current disc-specific key state.
    #[must_use]
    pub fn into_css_parts(self) -> (T, CssState) {
        let state = CssState {
            block_count: self.block_count,
            css_keys: self.css_keys,
            acquired_keys: self.acquired_keys,
            disc_key: self.disc_key,
            disc_key_verified: self.disc_key_verified,
            player_key: self.player_key,
            css_scope: self.css_scope,
            scoped_keys: self.scoped_keys,
        };
        (self.transport, state)
    }

    /// Returns the underlying transport.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.transport
    }

    /// Borrows the underlying transport for multiplexed companion operations.
    ///
    /// Media parsers use this to emit independent A/V traffic on the same
    /// session between synchronous block reads without exposing drive geometry
    /// internals.
    #[must_use]
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }
}

impl<T: MmcTransport> BlockDevice for DvdMmcDevice<T> {
    type Error = MmcDeviceError<T::Error>;

    fn block_size(&self) -> u32 {
        DVD_SECTOR_SIZE
    }

    fn block_count(&self) -> Option<u64> {
        Some(self.block_count)
    }

    fn read_exact_blocks(&mut self, first_lba: u64, dst: &mut [u8]) -> Result<(), Self::Error> {
        let generation = self.transport.css_media_generation();
        if generation != self.css_keys.generation() {
            self.invalidate_css(generation);
        }
        if !dst.len().is_multiple_of(DVD_SECTOR_BYTES) {
            return Err(MmcDeviceError::UnalignedBuffer { len: dst.len() });
        }
        let total_blocks = dst.len() / DVD_SECTOR_BYTES;
        if total_blocks == 0 {
            return Ok(());
        }
        let end_lba = first_lba
            .checked_add(u64::try_from(total_blocks).map_err(|_| MmcDeviceError::OutOfRange)?)
            .ok_or(MmcDeviceError::OutOfRange)?;
        if first_lba > u64::from(u32::MAX) || end_lba > self.block_count {
            return Err(MmcDeviceError::OutOfRange);
        }

        for (chunk_index, chunk) in dst
            .chunks_mut(MAX_READ_BLOCKS * DVD_SECTOR_BYTES)
            .enumerate()
        {
            let chunk_blocks = chunk.len() / DVD_SECTOR_BYTES;
            let lba = first_lba
                + u64::try_from(chunk_index * MAX_READ_BLOCKS)
                    .map_err(|_| MmcDeviceError::OutOfRange)?;
            let request = MmcRequest::new(
                commands::read_12(
                    u32::try_from(lba).map_err(|_| MmcDeviceError::OutOfRange)?,
                    u32::try_from(chunk_blocks).map_err(|_| MmcDeviceError::OutOfRange)?,
                ),
                DataDirection::FromDrive,
                u32::try_from(chunk.len()).map_err(|_| MmcDeviceError::OutOfRange)?,
                READ_TIMEOUT_MS,
            );
            let completion = match self.transport.execute(request, chunk) {
                Ok(completion) => completion,
                Err(error) => {
                    self.invalidate_css(self.transport.css_media_generation());
                    return Err(MmcDeviceError::Transport(error));
                }
            };
            self.complete_read(lba, chunk, completion)?;
        }
        Ok(())
    }
}

fn clear_unit_attention<T: MmcTransport>(
    transport: &mut T,
) -> Result<(), MmcDeviceError<T::Error>> {
    // One report clears a unit-attention condition. The bound accommodates a
    // small queue of independent media/bus changes without polling forever.
    for _ in 0..4 {
        let completion = transport
            .execute(
                MmcRequest::new(
                    commands::test_unit_ready(),
                    DataDirection::None,
                    0,
                    COMMAND_TIMEOUT_MS,
                ),
                &mut [],
            )
            .map_err(MmcDeviceError::Transport)?;
        if completion.is_good() {
            return Ok(());
        }
        if completion.sense.sense_key() != Some(UNIT_ATTENTION_KEY) {
            return Err(MmcDeviceError::Command(completion.into()));
        }
    }
    let completion = transport
        .execute(
            MmcRequest::new(
                commands::test_unit_ready(),
                DataDirection::None,
                0,
                COMMAND_TIMEOUT_MS,
            ),
            &mut [],
        )
        .map_err(MmcDeviceError::Transport)?;
    if completion.is_good() {
        Ok(())
    } else {
        Err(MmcDeviceError::Command(completion.into()))
    }
}

pub(crate) fn execute_exact<T: MmcTransport>(
    transport: &mut T,
    request: MmcRequest,
    data: &mut [u8],
) -> Result<(), MmcDeviceError<T::Error>> {
    debug_assert_eq!(usize::try_from(request.transfer_len).ok(), Some(data.len()));
    let completion = transport
        .execute(request, data)
        .map_err(MmcDeviceError::Transport)?;
    check_completion(&completion, request.transfer_len)
}

fn check_completion<E>(completion: &MmcCompletion, expected: u32) -> Result<(), MmcDeviceError<E>> {
    if !completion.is_good() {
        let failure: MmcCommandFailure = (*completion).into();
        if failure.asc == Some(0x6f) {
            if matches!(failure.ascq, Some(4 | 5)) {
                return Err(MmcDeviceError::CssRegion);
            }
            if matches!(failure.ascq, Some(0..=2)) {
                return Err(MmcDeviceError::CssAuthentication);
            }
        }
        return Err(MmcDeviceError::Command(failure));
    }
    if completion.residual != 0 {
        return Err(MmcDeviceError::ShortTransfer {
            expected,
            residual: completion.residual,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, vec, vec::Vec};

    use dvd_p4_media_io::BlockDevice;

    use super::{DvdMmcDevice, MmcDeviceError};
    use crate::{MmcCompletion, MmcRequest, MmcTransport, SenseData};

    #[derive(Debug)]
    struct Reply {
        opcode: u8,
        data: Vec<u8>,
        completion: MmcCompletion,
    }

    #[derive(Debug)]
    struct FakeTransport {
        replies: VecDeque<Reply>,
        requests: Vec<MmcRequest>,
    }

    impl MmcTransport for FakeTransport {
        type Error = ();

        fn execute(
            &mut self,
            request: MmcRequest,
            data: &mut [u8],
        ) -> Result<MmcCompletion, Self::Error> {
            let reply = self.replies.pop_front().ok_or(())?;
            assert_eq!(request.cdb.as_bytes()[0], reply.opcode);
            assert_eq!(data.len(), reply.data.len());
            data.copy_from_slice(&reply.data);
            self.requests.push(request);
            Ok(reply.completion)
        }
    }

    fn completion() -> MmcCompletion {
        MmcCompletion {
            scsi_status: 0,
            host_status: 0,
            driver_status: 0,
            residual: 0,
            duration_ms: 1,
            sense: SenseData::EMPTY,
        }
    }

    fn probe_replies(block_count: u32) -> VecDeque<Reply> {
        let mut inquiry = vec![0; 36];
        inquiry[0] = 5;
        inquiry[1] = 0x80;
        VecDeque::from([
            Reply {
                opcode: 0x12,
                data: inquiry,
                completion: completion(),
            },
            Reply {
                opcode: 0,
                data: vec![],
                completion: completion(),
            },
            Reply {
                opcode: 0x25,
                data: [
                    (block_count - 1).to_be_bytes().as_slice(),
                    2_048_u32.to_be_bytes().as_slice(),
                ]
                .concat(),
                completion: completion(),
            },
        ])
    }

    #[test]
    fn probes_and_chunks_reads_at_thirty_two_sectors() {
        let mut replies = probe_replies(1_000);
        replies.extend([
            Reply {
                opcode: 0xa8,
                data: vec![0x5a; 32 * 2_048],
                completion: completion(),
            },
            Reply {
                opcode: 0xa8,
                data: vec![0xa5; 6 * 2_048],
                completion: completion(),
            },
        ]);
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        let mut device = DvdMmcDevice::probe(transport).unwrap();
        assert_eq!(device.block_count(), Some(1_000));

        let mut data = vec![0; 38 * 2_048];
        device.read_exact_blocks(20, &mut data).unwrap();
        assert!(data[..32 * 2_048].iter().all(|&byte| byte == 0x5a));
        assert!(data[32 * 2_048..].iter().all(|&byte| byte == 0xa5));

        let transport = device.into_inner();
        assert_eq!(
            transport.requests[3].cdb.as_bytes()[2..6],
            20_u32.to_be_bytes()
        );
        assert_eq!(
            transport.requests[4].cdb.as_bytes()[2..6],
            52_u32.to_be_bytes()
        );
    }

    #[test]
    fn clears_unit_attention_before_capacity() {
        let mut replies = probe_replies(10);
        let capacity = replies.pop_back().unwrap();
        replies.pop_back();
        let unit_attention = MmcCompletion {
            scsi_status: 2,
            sense: SenseData::new(&[0x70, 0, 0x06]).unwrap(),
            ..completion()
        };
        replies.extend([
            Reply {
                opcode: 0,
                data: vec![],
                completion: unit_attention,
            },
            Reply {
                opcode: 0,
                data: vec![],
                completion: completion(),
            },
            capacity,
        ]);
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        assert!(DvdMmcDevice::probe(transport).is_ok());
    }

    #[test]
    fn rejects_non_dvd_geometry_and_bad_ranges() {
        let mut replies = probe_replies(10);
        replies.back_mut().unwrap().data[7] = 1;
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        assert!(matches!(
            DvdMmcDevice::probe(transport),
            Err(MmcDeviceError::InvalidBlockSize { actual: 2_049 })
        ));

        let transport = FakeTransport {
            replies: probe_replies(10),
            requests: vec![],
        };
        let mut device = DvdMmcDevice::probe(transport).unwrap();
        assert_eq!(
            device.read_exact_blocks(9, &mut [0; 2 * 2_048]),
            Err(MmcDeviceError::OutOfRange)
        );
        assert_eq!(
            device.read_exact_blocks(0, &mut [0; 1]),
            Err(MmcDeviceError::UnalignedBuffer { len: 1 })
        );
    }

    #[test]
    fn rejects_non_removable_drive_and_short_read() {
        let mut replies = probe_replies(10);
        replies.front_mut().unwrap().data[1] = 0;
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        assert!(matches!(
            DvdMmcDevice::probe(transport),
            Err(MmcDeviceError::NotRemovable)
        ));

        let mut replies = probe_replies(10);
        replies.push_back(Reply {
            opcode: 0xa8,
            data: vec![0; 2_048],
            completion: MmcCompletion {
                residual: 2_048,
                ..completion()
            },
        });
        let transport = FakeTransport {
            replies,
            requests: vec![],
        };
        let mut device = DvdMmcDevice::probe(transport).unwrap();
        assert_eq!(
            device.read_exact_blocks(0, &mut [0; 2_048]),
            Err(MmcDeviceError::ShortTransfer {
                expected: 2_048,
                residual: 2_048,
            })
        );
    }
}
