#![no_std]
#![doc = "Constrained, read-only UDF 1.02 access for DVD-Video media."]

#[cfg(test)]
extern crate std;

use dvd_p4_media_io::{BlockDevice, DVD_SECTOR_SIZE};

const SECTOR_BYTES: usize = 2_048;
const ANCHOR_LBA: u32 = 256;
const MAX_VDS_BLOCKS: u32 = 256;
const MAX_DIRECTORY_BLOCKS: u32 = 32;
const TAG_ANCHOR: u16 = 2;
const TAG_PARTITION: u16 = 5;
const TAG_LOGICAL_VOLUME: u16 = 6;
const TAG_TERMINATING: u16 = 8;
const TAG_FILE_SET: u16 = 256;
const TAG_FILE_IDENTIFIER: u16 = 257;
const TAG_FILE_ENTRY: u16 = 261;
const FILE_TYPE_DIRECTORY: u8 = 4;
const FILE_TYPE_REGULAR: u8 = 5;
const FID_DIRECTORY: u8 = 1 << 1;
const FID_DELETED: u8 = 1 << 2;
const FID_PARENT: u8 = 1 << 3;

/// Absolute 2048-byte logical block address on the disc.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct DiscLba(pub u32);

/// Logical block number relative to the selected UDF partition.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct PartitionLbn(pub u32);

/// One recorded, contiguous file extent resolved to physical disc blocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UdfFile {
    /// First physical block of the extent.
    pub first_lba: DiscLba,
    /// Significant file bytes; the final sector can contain padding.
    pub information_length: u64,
    /// Allocated extent length in bytes.
    pub extent_length: u32,
    /// ECMA-167 ICB file type.
    pub file_type: u8,
}

impl UdfFile {
    /// Number of physical sectors occupied by the allocated extent.
    #[must_use]
    pub const fn extent_blocks(self) -> u32 {
        self.extent_length.div_ceil(DVD_SECTOR_SIZE)
    }

    /// Whether this entry is a directory.
    #[must_use]
    pub const fn is_directory(self) -> bool {
        self.file_type == FILE_TYPE_DIRECTORY
    }
}

/// Rejected UDF structure or backing-device operation.
#[derive(Debug, Eq, PartialEq)]
pub enum UdfError<E> {
    /// Backing block read failed.
    Device(E),
    /// UDF requires 2048-byte logical blocks for this profile.
    InvalidBlockSize(u32),
    /// A required descriptor was absent.
    MissingDescriptor(u16),
    /// Descriptor tag identifier was not the required value.
    WrongTag { expected: u16, actual: u16 },
    /// Descriptor tag checksum did not match its first sixteen bytes.
    TagChecksum,
    /// Descriptor CRC range was invalid or its CRC did not match.
    DescriptorCrc,
    /// Descriptor tag location did not match where it was read.
    TagLocation { expected: u32, actual: u32 },
    /// A bounded descriptor or allocation length was invalid.
    InvalidLength,
    /// A reserved or profile-constrained field was unsupported.
    Unsupported(&'static str),
    /// Checked address arithmetic failed or exceeded the medium/partition.
    OutOfRange,
    /// A requested path component was not present.
    NotFound,
    /// A non-directory was used as an intermediate path component.
    NotDirectory,
    /// Caller supplied an unaligned or out-of-file read.
    InvalidRead,
}

#[derive(Clone, Copy, Debug)]
struct LongAd {
    extent_length: u32,
    lbn: PartitionLbn,
    partition_reference: u16,
}

#[derive(Clone, Copy, Debug)]
struct Partition {
    number: u16,
    start: DiscLba,
    blocks: u32,
}

#[derive(Clone, Copy, Debug)]
struct LogicalVolume {
    sequence: u32,
    partition_number: u16,
    file_set: LongAd,
}

/// One validated directory identifier. Resolve it on the same mounted volume.
#[derive(Clone, Copy, Debug)]
pub struct DirectoryEntry {
    icb: LongAd,
    directory: bool,
}

/// Mounted single-partition UDF 1.02 volume.
#[derive(Debug)]
pub struct UdfReader<D> {
    device: D,
    partition: Partition,
    root_icb: LongAd,
}

/// Validated volume addresses, without sector data. The platform must discard
/// this record when the medium changes, even if its capacity stays the same.
#[derive(Clone, Copy, Debug)]
pub struct MountMetadata {
    partition: Partition,
    root_icb: LongAd,
    block_count: Option<u64>,
}

impl<D: BlockDevice> UdfReader<D> {
    /// Retains the parsed volume addresses for another borrow of this medium.
    pub fn mount_metadata(&self) -> MountMetadata {
        MountMetadata {
            partition: self.partition,
            root_icb: self.root_icb,
            block_count: self.device.block_count(),
        }
    }

    /// Reuses validated addresses on the same medium without reading sectors.
    /// The platform must first check its media generation.
    /// # Errors
    /// Rejects a changed block size or capacity.
    pub fn from_mount_metadata(
        device: D,
        metadata: MountMetadata,
    ) -> Result<Self, UdfError<D::Error>> {
        if device.block_size() != DVD_SECTOR_SIZE {
            return Err(UdfError::InvalidBlockSize(device.block_size()));
        }
        if device.block_count() != metadata.block_count {
            return Err(UdfError::OutOfRange);
        }
        Ok(Self {
            device,
            partition: metadata.partition,
            root_icb: metadata.root_icb,
        })
    }

    /// Mounts the constrained DVD-Video UDF profile from physical LBA 256.
    ///
    /// # Errors
    ///
    /// Returns a typed device, descriptor, profile, CRC, or address error.
    pub fn mount(mut device: D) -> Result<Self, UdfError<D::Error>> {
        if device.block_size() != DVD_SECTOR_SIZE {
            return Err(UdfError::InvalidBlockSize(device.block_size()));
        }

        let mut sector = [0_u8; SECTOR_BYTES];
        read_sector(&mut device, DiscLba(ANCHOR_LBA), &mut sector)?;
        validate_tag(&sector, TAG_ANCHOR, ANCHOR_LBA)?;
        let vds_length = le_u32(&sector, 16)?;
        let vds_lba = le_u32(&sector, 20)?;
        if vds_length == 0 || !vds_length.is_multiple_of(DVD_SECTOR_SIZE) {
            return Err(UdfError::InvalidLength);
        }
        let vds_blocks = vds_length / DVD_SECTOR_SIZE;
        if vds_blocks == 0 || vds_blocks > MAX_VDS_BLOCKS {
            return Err(UdfError::InvalidLength);
        }
        check_disc_range(&device, DiscLba(vds_lba), vds_blocks)?;

        let mut partition: Option<(u32, Partition)> = None;
        let mut logical_volume: Option<LogicalVolume> = None;
        let mut terminated = false;
        for index in 0..vds_blocks {
            let lba = vds_lba.checked_add(index).ok_or(UdfError::OutOfRange)?;
            read_sector(&mut device, DiscLba(lba), &mut sector)?;
            let tag_id = le_u16(&sector, 0)?;
            validate_tag(&sector, tag_id, lba)?;
            match tag_id {
                TAG_PARTITION => {
                    let sequence = le_u32(&sector, 16)?;
                    let candidate = parse_partition(&sector)?;
                    if partition.is_none_or(|(current, _)| sequence > current) {
                        partition = Some((sequence, candidate));
                    }
                }
                TAG_LOGICAL_VOLUME => {
                    let candidate = parse_logical_volume(&sector)?;
                    if logical_volume.is_none_or(|current| candidate.sequence > current.sequence) {
                        logical_volume = Some(candidate);
                    }
                }
                TAG_TERMINATING => {
                    terminated = true;
                    break;
                }
                1 | 3 | 4 | 7 | 9 => {}
                _ => return Err(UdfError::Unsupported("volume descriptor kind")),
            }
        }
        if !terminated {
            return Err(UdfError::MissingDescriptor(TAG_TERMINATING));
        }
        let (_, partition) = partition.ok_or(UdfError::MissingDescriptor(TAG_PARTITION))?;
        let logical_volume =
            logical_volume.ok_or(UdfError::MissingDescriptor(TAG_LOGICAL_VOLUME))?;
        if logical_volume.partition_number != partition.number
            || logical_volume.file_set.partition_reference != 0
        {
            return Err(UdfError::Unsupported("partition map"));
        }
        check_partition_extent(&device, partition, logical_volume.file_set)?;

        let file_set_lba = partition_lba(partition, logical_volume.file_set.lbn)?;
        read_sector(&mut device, file_set_lba, &mut sector)?;
        validate_tag(&sector, TAG_FILE_SET, logical_volume.file_set.lbn.0)?;
        let root_icb = parse_long_ad(&sector, 400)?;
        if root_icb.partition_reference != 0 {
            return Err(UdfError::Unsupported("root ICB partition reference"));
        }
        check_partition_extent(&device, partition, root_icb)?;

        Ok(Self {
            device,
            partition,
            root_icb,
        })
    }

    /// Resolves an ASCII path relative to the UDF root directory.
    ///
    /// DVD-Video names use the UDF 1.02 eight-bit compressed form. Components
    /// must omit separators; for example `&["VIDEO_TS", "VIDEO_TS.IFO"]`.
    ///
    /// # Errors
    ///
    /// Returns a typed descriptor, directory, path, device, or address error.
    pub fn find(&mut self, components: &[&str]) -> Result<UdfFile, UdfError<D::Error>> {
        if components.is_empty() {
            return self.read_file_entry(self.root_icb);
        }
        let mut icb = self.root_icb;
        for (index, component) in components.iter().enumerate() {
            if component.is_empty() || component.as_bytes().contains(&b'/') || !component.is_ascii()
            {
                return Err(UdfError::Unsupported("path component"));
            }
            let directory = self.read_file_entry(icb)?;
            if !directory.is_directory() {
                return Err(UdfError::NotDirectory);
            }
            let child = self.find_in_directory(directory, component.as_bytes())?;
            icb = child.0;
            if index + 1 == components.len() {
                let file = self.read_file_entry(icb)?;
                if child.1 != file.is_directory() {
                    return Err(UdfError::Unsupported("directory characteristic mismatch"));
                }
                return Ok(file);
            }
        }
        Err(UdfError::NotFound)
    }

    /// Resolves several ASCII child names in one directory scan. Missing
    /// children have no entry. Storage is bounded by the requested name count.
    /// # Errors
    /// Returns a descriptor, directory, path, device, or address error.
    pub fn find_children<const N: usize>(
        &mut self,
        directory: UdfFile,
        names: &[&str; N],
    ) -> Result<[Option<UdfFile>; N], UdfError<D::Error>> {
        if !directory.is_directory() {
            return Err(UdfError::NotDirectory);
        }
        for name in names {
            if name.is_empty() || name.as_bytes().contains(&b'/') || !name.is_ascii() {
                return Err(UdfError::Unsupported("path component"));
            }
        }
        let mut entries = [None; N];
        self.walk_directory(directory, |encoded, bytes| {
            for (slot, name) in entries.iter_mut().zip(names) {
                if slot.is_none() && compressed_name_eq(encoded, name.as_bytes())? {
                    *slot = Some(directory_entry(bytes)?);
                }
            }
            Ok(entries.iter().any(Option::is_none))
        })?;
        let mut files = [None; N];
        for (slot, entry) in files.iter_mut().zip(entries) {
            if let Some(entry) = entry {
                *slot = Some(self.resolve_entry(entry)?);
            }
        }
        Ok(files)
    }

    /// Reads whole sectors from a resolved contiguous file extent.
    ///
    /// # Errors
    ///
    /// Returns [`UdfError::InvalidRead`] unless `dst` is sector-aligned and the
    /// requested allocated blocks lie entirely inside `file`.
    pub fn read_file_blocks(
        &mut self,
        file: UdfFile,
        first_block: u32,
        dst: &mut [u8],
    ) -> Result<(), UdfError<D::Error>> {
        if !dst.len().is_multiple_of(SECTOR_BYTES) {
            return Err(UdfError::InvalidRead);
        }
        let blocks = u32::try_from(dst.len() / SECTOR_BYTES).map_err(|_| UdfError::InvalidRead)?;
        let end = first_block
            .checked_add(blocks)
            .ok_or(UdfError::InvalidRead)?;
        if end > file.extent_blocks() {
            return Err(UdfError::InvalidRead);
        }
        let first_lba = file
            .first_lba
            .0
            .checked_add(first_block)
            .ok_or(UdfError::OutOfRange)?;
        self.device
            .read_exact_blocks(u64::from(first_lba), dst)
            .map_err(UdfError::Device)
    }

    /// Returns the backing device.
    #[must_use]
    pub fn into_inner(self) -> D {
        self.device
    }

    /// Borrows the backing block device between filesystem reads.
    #[must_use]
    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    fn read_file_entry(&mut self, icb: LongAd) -> Result<UdfFile, UdfError<D::Error>> {
        check_partition_extent(&self.device, self.partition, icb)?;
        let lba = partition_lba(self.partition, icb.lbn)?;
        let mut sector = [0_u8; SECTOR_BYTES];
        read_sector(&mut self.device, lba, &mut sector)?;
        let descriptor_len = usize::try_from(icb.extent_length)
            .map_err(|_| UdfError::InvalidLength)?
            .min(sector.len());
        let descriptor = sector
            .get(..descriptor_len)
            .ok_or(UdfError::InvalidLength)?;
        validate_tag(descriptor, TAG_FILE_ENTRY, icb.lbn.0)?;

        if le_u16(descriptor, 20)? != 4 {
            return Err(UdfError::Unsupported("ICB strategy"));
        }
        let file_type = *descriptor.get(27).ok_or(UdfError::InvalidLength)?;
        if !matches!(file_type, FILE_TYPE_DIRECTORY | FILE_TYPE_REGULAR) {
            return Err(UdfError::Unsupported("ICB file type"));
        }
        let allocation_type = le_u16(descriptor, 34)? & 0x0007;
        if allocation_type != 0 {
            return Err(UdfError::Unsupported("allocation descriptor type"));
        }
        let information_length = le_u64(descriptor, 56)?;
        let extended_attributes =
            usize::try_from(le_u32(descriptor, 168)?).map_err(|_| UdfError::InvalidLength)?;
        let allocation_bytes =
            usize::try_from(le_u32(descriptor, 172)?).map_err(|_| UdfError::InvalidLength)?;
        if allocation_bytes != 8 {
            return Err(UdfError::Unsupported("single short allocation descriptor"));
        }
        let ad_offset = 176_usize
            .checked_add(extended_attributes)
            .ok_or(UdfError::InvalidLength)?;
        let ad_end = ad_offset
            .checked_add(allocation_bytes)
            .ok_or(UdfError::InvalidLength)?;
        if ad_end > descriptor.len() {
            return Err(UdfError::InvalidLength);
        }
        let raw_extent_length = le_u32(descriptor, ad_offset)?;
        if raw_extent_length >> 30 != 0 {
            return Err(UdfError::Unsupported("unrecorded file extent"));
        }
        let extent_length = raw_extent_length & 0x3fff_ffff;
        if extent_length == 0 || u64::from(extent_length) < information_length {
            return Err(UdfError::InvalidLength);
        }
        let extent_lbn = PartitionLbn(le_u32(descriptor, ad_offset + 4)?);
        let allocation = LongAd {
            extent_length,
            lbn: extent_lbn,
            partition_reference: 0,
        };
        check_partition_extent(&self.device, self.partition, allocation)?;
        Ok(UdfFile {
            first_lba: partition_lba(self.partition, extent_lbn)?,
            information_length,
            extent_length,
            file_type,
        })
    }

    /// Visits live child identifiers in a bounded directory. Names use the raw
    /// ECMA-167 compressed Unicode representation. Parent/deleted entries are omitted.
    /// # Errors
    /// Rejects invalid descriptors, unsupported directory extents, or device errors.
    pub fn visit_directory(
        &mut self,
        directory: UdfFile,
        mut emit: impl FnMut(&[u8], DirectoryEntry),
    ) -> Result<(), UdfError<D::Error>> {
        if !directory.is_directory() {
            return Err(UdfError::NotDirectory);
        }
        self.walk_directory(directory, |name, bytes| {
            emit(name, directory_entry(bytes)?);
            Ok(true)
        })
    }

    /// Resolves a child obtained from this mounted volume's directory visitor.
    /// # Errors
    /// Rejects invalid file descriptors, allocation bounds, or type disagreements.
    pub fn resolve_entry(&mut self, entry: DirectoryEntry) -> Result<UdfFile, UdfError<D::Error>> {
        let file = self.read_file_entry(entry.icb)?;
        if entry.directory != file.is_directory() {
            return Err(UdfError::Unsupported("directory characteristic mismatch"));
        }
        Ok(file)
    }

    fn find_in_directory(
        &mut self,
        directory: UdfFile,
        wanted: &[u8],
    ) -> Result<(LongAd, bool), UdfError<D::Error>> {
        let mut found = None;
        self.walk_directory(directory, |name, bytes| {
            if compressed_name_eq(name, wanted)? {
                let entry = directory_entry(bytes)?;
                found = Some((entry.icb, entry.directory));
                Ok(false)
            } else {
                Ok(true)
            }
        })?;
        found.ok_or(UdfError::NotFound)
    }

    /// Scans a directory of at most [`MAX_DIRECTORY_BLOCKS`] blocks through a
    /// two-block window, so a File Identifier Descriptor may straddle a block
    /// boundary.
    fn walk_directory(
        &mut self,
        directory: UdfFile,
        mut emit: impl FnMut(&[u8], &[u8]) -> Result<bool, UdfError<D::Error>>,
    ) -> Result<(), UdfError<D::Error>> {
        let blocks = directory.extent_blocks();
        if blocks == 0
            || blocks > MAX_DIRECTORY_BLOCKS
            || directory.information_length > u64::from(directory.extent_length)
        {
            return Err(UdfError::Unsupported("directory extent"));
        }
        let used =
            usize::try_from(directory.information_length).map_err(|_| UdfError::InvalidLength)?;
        let directory_lbn = directory
            .first_lba
            .0
            .checked_sub(self.partition.start.0)
            .ok_or(UdfError::OutOfRange)?;
        let mut window = [0_u8; 2 * SECTOR_BYTES];
        let mut window_block = 0_u32;
        let mut loaded = self.load_directory_window(directory, window_block, &mut window)?;
        let mut offset = 0_usize;
        while offset < used {
            let window_start = usize::try_from(window_block)
                .ok()
                .and_then(|block| block.checked_mul(SECTOR_BYTES))
                .ok_or(UdfError::OutOfRange)?;
            if offset >= window_start + SECTOR_BYTES {
                window.copy_within(SECTOR_BYTES.., 0);
                window_block += 1;
                loaded = if window_block + 1 < blocks {
                    let second = window
                        .last_chunk_mut::<SECTOR_BYTES>()
                        .ok_or(UdfError::InvalidLength)?;
                    self.read_directory_block(directory, window_block + 1, second)?;
                    2
                } else {
                    1
                };
                continue;
            }
            let window_end = (window_start + loaded * SECTOR_BYTES).min(used);
            let remaining = &window[offset - window_start..window_end - window_start];
            if remaining.iter().all(|&byte| byte == 0) {
                break;
            }
            if remaining.len() < 38 {
                return Err(UdfError::InvalidLength);
            }
            let fid_lbn = directory_lbn
                .checked_add(window_block)
                .ok_or(UdfError::OutOfRange)?;
            validate_tag(remaining, TAG_FILE_IDENTIFIER, fid_lbn)?;
            let characteristics = remaining[18];
            if characteristics & 0xf0 != 0 {
                return Err(UdfError::Unsupported("file characteristics"));
            }
            let name_length = usize::from(remaining[19]);
            let implementation_use = usize::from(le_u16(remaining, 36)?);
            let name_offset = 38_usize
                .checked_add(implementation_use)
                .ok_or(UdfError::InvalidLength)?;
            let unpadded = name_offset
                .checked_add(name_length)
                .ok_or(UdfError::InvalidLength)?;
            let record_length = align_four(unpadded).ok_or(UdfError::InvalidLength)?;
            if record_length > remaining.len() {
                return Err(UdfError::InvalidLength);
            }
            let name = &remaining[name_offset..unpadded];
            let is_parent = characteristics & FID_PARENT != 0;
            let is_deleted = characteristics & FID_DELETED != 0;
            if !is_parent && !is_deleted && !emit(name, remaining)? {
                return Ok(());
            }
            offset = offset
                .checked_add(record_length)
                .ok_or(UdfError::InvalidLength)?;
        }
        Ok(())
    }

    /// Fills the window from `first_block` and returns how many blocks it holds.
    fn load_directory_window(
        &mut self,
        directory: UdfFile,
        first_block: u32,
        window: &mut [u8; 2 * SECTOR_BYTES],
    ) -> Result<usize, UdfError<D::Error>> {
        let (first, second) = window.split_at_mut(SECTOR_BYTES);
        let first = first
            .first_chunk_mut::<SECTOR_BYTES>()
            .ok_or(UdfError::InvalidLength)?;
        self.read_directory_block(directory, first_block, first)?;
        if first_block + 1 < directory.extent_blocks() {
            let second = second
                .first_chunk_mut::<SECTOR_BYTES>()
                .ok_or(UdfError::InvalidLength)?;
            self.read_directory_block(directory, first_block + 1, second)?;
            Ok(2)
        } else {
            Ok(1)
        }
    }

    fn read_directory_block(
        &mut self,
        directory: UdfFile,
        block: u32,
        sector: &mut [u8; SECTOR_BYTES],
    ) -> Result<(), UdfError<D::Error>> {
        let lba = directory
            .first_lba
            .0
            .checked_add(block)
            .ok_or(UdfError::OutOfRange)?;
        read_sector(&mut self.device, DiscLba(lba), sector)
    }
}

fn parse_partition<E>(sector: &[u8]) -> Result<Partition, UdfError<E>> {
    if sector.get(25..31) != Some(&b"+NSR02"[..]) {
        return Err(UdfError::Unsupported("partition contents"));
    }
    let start = le_u32(sector, 188)?;
    let blocks = le_u32(sector, 192)?;
    if blocks == 0 {
        return Err(UdfError::InvalidLength);
    }
    Ok(Partition {
        number: le_u16(sector, 22)?,
        start: DiscLba(start),
        blocks,
    })
}

fn parse_logical_volume<E>(sector: &[u8]) -> Result<LogicalVolume, UdfError<E>> {
    if le_u32(sector, 212)? != DVD_SECTOR_SIZE {
        return Err(UdfError::Unsupported("logical block size"));
    }
    if sector.get(217..236) != Some(&b"*OSTA UDF Compliant"[..]) {
        return Err(UdfError::Unsupported("domain identifier"));
    }
    if le_u32(sector, 264)? != 6 || le_u32(sector, 268)? != 1 {
        return Err(UdfError::Unsupported("partition map count"));
    }
    if sector.get(440) != Some(&1) || sector.get(441) != Some(&6) {
        return Err(UdfError::Unsupported("Type 1 partition map"));
    }
    Ok(LogicalVolume {
        sequence: le_u32(sector, 16)?,
        partition_number: le_u16(sector, 444)?,
        file_set: parse_long_ad(sector, 248)?,
    })
}

fn parse_long_ad<E>(bytes: &[u8], offset: usize) -> Result<LongAd, UdfError<E>> {
    let raw_length = le_u32(bytes, offset)?;
    if raw_length >> 30 != 0 {
        return Err(UdfError::Unsupported(
            "unrecorded long allocation descriptor",
        ));
    }
    let extent_length = raw_length & 0x3fff_ffff;
    if extent_length == 0 {
        return Err(UdfError::InvalidLength);
    }
    Ok(LongAd {
        extent_length,
        lbn: PartitionLbn(le_u32(bytes, offset + 4)?),
        partition_reference: le_u16(bytes, offset + 8)?,
    })
}

fn directory_entry<E>(bytes: &[u8]) -> Result<DirectoryEntry, UdfError<E>> {
    let icb = parse_long_ad(bytes, 20)?;
    if icb.partition_reference != 0 {
        return Err(UdfError::Unsupported("child ICB partition reference"));
    }
    Ok(DirectoryEntry {
        icb,
        directory: bytes[18] & FID_DIRECTORY != 0,
    })
}

fn compressed_name_eq<E>(encoded: &[u8], wanted: &[u8]) -> Result<bool, UdfError<E>> {
    let Some((&compression, name)) = encoded.split_first() else {
        return Ok(false);
    };
    if compression != 8 {
        return Err(UdfError::Unsupported("compressed Unicode width"));
    }
    Ok(name == wanted)
}

fn validate_tag<E>(
    bytes: &[u8],
    expected_id: u16,
    expected_location: u32,
) -> Result<(), UdfError<E>> {
    if bytes.len() < 16 {
        return Err(UdfError::InvalidLength);
    }
    let actual_id = le_u16(bytes, 0)?;
    if actual_id != expected_id {
        return Err(UdfError::WrongTag {
            expected: expected_id,
            actual: actual_id,
        });
    }
    let checksum = bytes
        .iter()
        .take(16)
        .enumerate()
        .filter(|(index, _)| *index != 4)
        .fold(0_u8, |sum, (_, byte)| sum.wrapping_add(*byte));
    if checksum != bytes[4] || bytes[5] != 0 {
        return Err(UdfError::TagChecksum);
    }
    let actual_location = le_u32(bytes, 12)?;
    if actual_location != expected_location {
        return Err(UdfError::TagLocation {
            expected: expected_location,
            actual: actual_location,
        });
    }
    let crc_length = usize::from(le_u16(bytes, 10)?);
    let crc_end = 16_usize
        .checked_add(crc_length)
        .ok_or(UdfError::DescriptorCrc)?;
    let crc_bytes = bytes.get(16..crc_end).ok_or(UdfError::DescriptorCrc)?;
    if descriptor_crc(crc_bytes) != le_u16(bytes, 8)? {
        return Err(UdfError::DescriptorCrc);
    }
    Ok(())
}

fn descriptor_crc(bytes: &[u8]) -> u16 {
    const NIBBLE: [u16; 16] = [
        0x0000, 0x1021, 0x2042, 0x3063, 0x4084, 0x50a5, 0x60c6, 0x70e7, 0x8108, 0x9129, 0xa14a,
        0xb16b, 0xc18c, 0xd1ad, 0xe1ce, 0xf1ef,
    ];
    let mut crc = 0_u16;
    for &byte in bytes {
        let high = usize::from(((crc >> 12) as u8) ^ (byte >> 4));
        crc = (crc << 4) ^ NIBBLE[high];
        let low = usize::from(((crc >> 12) as u8) ^ (byte & 0x0f));
        crc = (crc << 4) ^ NIBBLE[low];
    }
    crc
}

fn partition_lba<E>(partition: Partition, lbn: PartitionLbn) -> Result<DiscLba, UdfError<E>> {
    if lbn.0 >= partition.blocks {
        return Err(UdfError::OutOfRange);
    }
    Ok(DiscLba(
        partition
            .start
            .0
            .checked_add(lbn.0)
            .ok_or(UdfError::OutOfRange)?,
    ))
}

fn check_partition_extent<D: BlockDevice>(
    device: &D,
    partition: Partition,
    extent: LongAd,
) -> Result<(), UdfError<D::Error>> {
    let blocks = extent.extent_length.div_ceil(DVD_SECTOR_SIZE);
    let end = extent
        .lbn
        .0
        .checked_add(blocks)
        .ok_or(UdfError::OutOfRange)?;
    if extent.partition_reference != 0 || end > partition.blocks {
        return Err(UdfError::OutOfRange);
    }
    let first = partition_lba(partition, extent.lbn)?;
    check_disc_range(device, first, blocks)
}

fn check_disc_range<D: BlockDevice>(
    device: &D,
    first: DiscLba,
    blocks: u32,
) -> Result<(), UdfError<D::Error>> {
    let end = u64::from(first.0)
        .checked_add(u64::from(blocks))
        .ok_or(UdfError::OutOfRange)?;
    if device.block_count().is_some_and(|count| end > count) {
        return Err(UdfError::OutOfRange);
    }
    Ok(())
}

fn read_sector<D: BlockDevice>(
    device: &mut D,
    lba: DiscLba,
    sector: &mut [u8; SECTOR_BYTES],
) -> Result<(), UdfError<D::Error>> {
    device
        .read_exact_blocks(u64::from(lba.0), sector)
        .map_err(UdfError::Device)
}

fn le_u16<E>(bytes: &[u8], offset: usize) -> Result<u16, UdfError<E>> {
    let field: [u8; 2] = bytes
        .get(offset..offset.checked_add(2).ok_or(UdfError::InvalidLength)?)
        .ok_or(UdfError::InvalidLength)?
        .try_into()
        .map_err(|_| UdfError::InvalidLength)?;
    Ok(u16::from_le_bytes(field))
}

fn le_u32<E>(bytes: &[u8], offset: usize) -> Result<u32, UdfError<E>> {
    let field: [u8; 4] = bytes
        .get(offset..offset.checked_add(4).ok_or(UdfError::InvalidLength)?)
        .ok_or(UdfError::InvalidLength)?
        .try_into()
        .map_err(|_| UdfError::InvalidLength)?;
    Ok(u32::from_le_bytes(field))
}

fn le_u64<E>(bytes: &[u8], offset: usize) -> Result<u64, UdfError<E>> {
    let field: [u8; 8] = bytes
        .get(offset..offset.checked_add(8).ok_or(UdfError::InvalidLength)?)
        .ok_or(UdfError::InvalidLength)?
        .try_into()
        .map_err(|_| UdfError::InvalidLength)?;
    Ok(u64::from_le_bytes(field))
}

fn align_four(value: usize) -> Option<usize> {
    value.checked_add(3).map(|rounded| rounded & !3)
}

#[cfg(test)]
mod tests {
    use std::format;
    use std::vec;
    use std::vec::Vec;

    use super::*;

    const IMAGE_BLOCKS: usize = 1_000;
    const PARTITION_START: u32 = 300;

    #[derive(Clone, Debug)]
    struct MemoryDisc {
        bytes: Vec<u8>,
        reads: Vec<u64>,
    }

    impl BlockDevice for MemoryDisc {
        type Error = ();

        fn block_size(&self) -> u32 {
            DVD_SECTOR_SIZE
        }

        fn block_count(&self) -> Option<u64> {
            Some(u64::try_from(self.bytes.len() / SECTOR_BYTES).unwrap())
        }

        fn read_exact_blocks(&mut self, first_lba: u64, dst: &mut [u8]) -> Result<(), Self::Error> {
            self.reads.push(first_lba);
            if !dst.len().is_multiple_of(SECTOR_BYTES) {
                return Err(());
            }
            let offset = usize::try_from(first_lba)
                .ok()
                .and_then(|lba| lba.checked_mul(SECTOR_BYTES))
                .ok_or(())?;
            let end = offset.checked_add(dst.len()).ok_or(())?;
            dst.copy_from_slice(self.bytes.get(offset..end).ok_or(())?);
            Ok(())
        }
    }

    fn fixture() -> MemoryDisc {
        let mut disc = MemoryDisc {
            bytes: vec![0; IMAGE_BLOCKS * SECTOR_BYTES],
            reads: Vec::new(),
        };

        {
            let anchor = sector_mut(&mut disc, 256);
            put_u32(anchor, 16, 3 * DVD_SECTOR_SIZE);
            put_u32(anchor, 20, 257);
            finish_tag(anchor, TAG_ANCHOR, 256, 512);
        }
        {
            let partition = sector_mut(&mut disc, 257);
            put_u32(partition, 16, 1);
            put_u16(partition, 22, 0);
            partition[25..31].copy_from_slice(b"+NSR02");
            put_u32(partition, 184, 1);
            put_u32(partition, 188, PARTITION_START);
            put_u32(partition, 192, 600);
            finish_tag(partition, TAG_PARTITION, 257, 512);
        }
        {
            let logical = sector_mut(&mut disc, 258);
            put_u32(logical, 16, 2);
            put_u32(logical, 212, DVD_SECTOR_SIZE);
            logical[217..236].copy_from_slice(b"*OSTA UDF Compliant");
            put_long_ad(logical, 248, DVD_SECTOR_SIZE, 10, 0);
            put_u32(logical, 264, 6);
            put_u32(logical, 268, 1);
            logical[440..446].copy_from_slice(&[1, 6, 1, 0, 0, 0]);
            finish_tag(logical, TAG_LOGICAL_VOLUME, 258, 446);
        }
        finish_tag(sector_mut(&mut disc, 259), TAG_TERMINATING, 259, 512);

        {
            let file_set = sector_mut(&mut disc, PARTITION_START + 10);
            put_long_ad(file_set, 400, DVD_SECTOR_SIZE, 20, 0);
            finish_tag(file_set, TAG_FILE_SET, 10, 512);
        }

        put_file_entry(&mut disc, 20, FILE_TYPE_DIRECTORY, 48, DVD_SECTOR_SIZE, 30);
        put_file_entry(&mut disc, 21, FILE_TYPE_DIRECTORY, 52, DVD_SECTOR_SIZE, 31);
        put_file_entry(&mut disc, 22, FILE_TYPE_REGULAR, 3_000, 4_096, 40);

        put_fid(&mut disc, 30, 0, "VIDEO_TS", 21, true);
        put_fid(&mut disc, 31, 0, "VIDEO_TS.IFO", 22, false);

        let first_data = sector_mut(&mut disc, PARTITION_START + 40);
        first_data[..16].copy_from_slice(b"DVDVIDEO-IFO-M0!");
        let second_data = sector_mut(&mut disc, PARTITION_START + 41);
        second_data[..8].copy_from_slice(b"TAIL-M1!");
        disc
    }

    #[test]
    fn mounts_and_walks_video_ts_to_one_physical_extent() {
        let mut reader = UdfReader::mount(fixture()).unwrap();
        let root = reader.find(&[]).unwrap();
        assert!(root.is_directory());

        let video_ts = reader.find(&["VIDEO_TS"]).unwrap();
        assert!(video_ts.is_directory());
        let ifo = reader.find(&["VIDEO_TS", "VIDEO_TS.IFO"]).unwrap();
        assert_eq!(
            ifo,
            UdfFile {
                first_lba: DiscLba(340),
                information_length: 3_000,
                extent_length: 4_096,
                file_type: FILE_TYPE_REGULAR,
            }
        );

        let mut data = [0; 2 * SECTOR_BYTES];
        reader.read_file_blocks(ifo, 0, &mut data).unwrap();
        assert_eq!(&data[..16], b"DVDVIDEO-IFO-M0!");
        assert_eq!(&data[SECTOR_BYTES..SECTOR_BYTES + 8], b"TAIL-M1!");
    }

    #[test]
    fn walks_a_directory_whose_identifiers_span_a_block_boundary() {
        const RECORD: usize = 52;
        let mut disc = fixture();
        put_file_entry(
            &mut disc,
            21,
            FILE_TYPE_DIRECTORY,
            41 * RECORD as u64,
            2 * DVD_SECTOR_SIZE,
            31,
        );
        for index in 0..39 {
            put_fid(
                &mut disc,
                31,
                index * RECORD,
                &format!("FILL_{index:02}.BIN"),
                22,
                false,
            );
        }
        assert_eq!(39 * RECORD + RECORD / 2, SECTOR_BYTES + 6);
        put_fid(&mut disc, 31, 39 * RECORD, "VIDEO_TS.IFO", 22, false);
        put_fid(&mut disc, 31, 40 * RECORD, "VTS_01_0.IFO", 22, false);

        let mut reader = UdfReader::mount(disc).unwrap();
        let straddling = reader.find(&["VIDEO_TS", "VIDEO_TS.IFO"]).unwrap();
        assert_eq!(straddling.first_lba, DiscLba(340));
        let second_block = reader.find(&["VIDEO_TS", "VTS_01_0.IFO"]).unwrap();
        assert_eq!(second_block.first_lba, DiscLba(340));
        let directory = reader.find(&["VIDEO_TS"]).unwrap();
        reader.device_mut().reads.clear();
        let children = reader
            .find_children(directory, &["VTS_01_0.IFO", "MISSING.BIN", "VIDEO_TS.IFO"])
            .unwrap();
        assert_eq!(children, [Some(second_block), None, Some(straddling)]);
        for lba in [331, 332] {
            assert_eq!(
                reader
                    .device_mut()
                    .reads
                    .iter()
                    .filter(|&&read| read == lba)
                    .count(),
                1,
                "each directory sector is read once for all names"
            );
        }
        let mut entries = Vec::new();
        reader
            .visit_directory(directory, |name, entry| {
                entries.push((name.to_vec(), entry));
            })
            .unwrap();
        assert_eq!(entries.len(), 41);
        assert_eq!(entries[39].0, b"\x08VIDEO_TS.IFO");
        assert_eq!(reader.resolve_entry(entries[39].1).unwrap(), straddling);
        assert_eq!(reader.resolve_entry(entries[40].1).unwrap(), second_block);
        assert_eq!(
            reader.visit_directory(straddling, |_, _| {}),
            Err(UdfError::NotDirectory)
        );
        assert_eq!(
            reader.find(&["VIDEO_TS", "MISSING.BIN"]),
            Err(UdfError::NotFound)
        );
    }

    #[test]
    fn directory_visitor_omits_dead_entries_and_checks_resolved_type() {
        let mut disc = fixture();
        put_file_entry(
            &mut disc,
            21,
            FILE_TYPE_DIRECTORY,
            3 * 52,
            DVD_SECTOR_SIZE,
            31,
        );
        for (n, name) in ["PARENT0.BIN", "DELETED.BIN", "MISMATCH.BI"]
            .iter()
            .enumerate()
        {
            put_fid(&mut disc, 31, n * 52, name, 22, n == 2);
        }
        for (n, flag) in [FID_PARENT, FID_DELETED].iter().enumerate() {
            let start = (PARTITION_START as usize + 31) * SECTOR_BYTES + n * 52;
            let record = &mut disc.bytes[start..start + 52];
            record[18] |= flag;
            finish_tag(record, TAG_FILE_IDENTIFIER, 31, 50);
        }
        let mut reader = UdfReader::mount(disc).unwrap();
        let directory = reader.find(&["VIDEO_TS"]).unwrap();
        let mut entries = Vec::new();
        reader
            .visit_directory(directory, |_, entry| entries.push(entry))
            .unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(
            reader.resolve_entry(entries[0]),
            Err(UdfError::Unsupported("directory characteristic mismatch"))
        );
    }

    #[test]
    fn rejects_directories_beyond_the_bounded_block_count() {
        let mut disc = fixture();
        put_file_entry(
            &mut disc,
            21,
            FILE_TYPE_DIRECTORY,
            52,
            (MAX_DIRECTORY_BLOCKS + 1) * DVD_SECTOR_SIZE,
            31,
        );
        let mut reader = UdfReader::mount(disc).unwrap();
        assert_eq!(
            reader.find(&["VIDEO_TS", "VIDEO_TS.IFO"]),
            Err(UdfError::Unsupported("directory extent"))
        );
    }

    #[test]
    fn retained_mount_avoids_reads_and_rejects_changed_capacity() {
        let mut reader = UdfReader::mount(fixture()).unwrap();
        let expected = reader.find(&["VIDEO_TS", "VIDEO_TS.IFO"]).unwrap();
        let mount = reader.mount_metadata();
        let mut disc = reader.into_inner();
        disc.reads.clear();
        let mut reader = UdfReader::from_mount_metadata(disc, mount).unwrap();
        assert!(reader.device_mut().reads.is_empty());
        assert_eq!(
            reader.find(&["VIDEO_TS", "VIDEO_TS.IFO"]).unwrap(),
            expected
        );
        let mut disc = reader.into_inner();
        disc.bytes.truncate(disc.bytes.len() - SECTOR_BYTES);
        assert!(matches!(
            UdfReader::from_mount_metadata(disc, mount),
            Err(UdfError::OutOfRange)
        ));
    }

    #[test]
    fn rejects_tag_checksum_crc_and_location_independently() {
        let mut bad_checksum = fixture();
        sector_mut(&mut bad_checksum, 256)[4] ^= 1;
        assert_eq!(
            UdfReader::mount(bad_checksum).unwrap_err(),
            UdfError::TagChecksum
        );

        let mut bad_crc = fixture();
        sector_mut(&mut bad_crc, 256)[32] ^= 1;
        assert_eq!(
            UdfReader::mount(bad_crc).unwrap_err(),
            UdfError::DescriptorCrc
        );

        let mut bad_location = fixture();
        let anchor = sector_mut(&mut bad_location, 256);
        finish_tag(anchor, TAG_ANCHOR, 255, 512);
        assert_eq!(
            UdfReader::mount(bad_location).unwrap_err(),
            UdfError::TagLocation {
                expected: 256,
                actual: 255,
            }
        );
    }

    #[test]
    fn rejects_a_validly_tagged_non_short_file_entry() {
        let mut disc = fixture();
        let entry = sector_mut(&mut disc, PARTITION_START + 22);
        put_u16(entry, 34, 1);
        finish_tag(entry, TAG_FILE_ENTRY, 22, 184);
        let mut reader = UdfReader::mount(disc).unwrap();
        assert_eq!(
            reader.find(&["VIDEO_TS", "VIDEO_TS.IFO"]),
            Err(UdfError::Unsupported("allocation descriptor type"))
        );
    }

    #[test]
    fn rejects_a_file_entry_larger_than_its_icb_extent() {
        let mut disc = fixture();
        let file_set = sector_mut(&mut disc, PARTITION_START + 10);
        put_long_ad(file_set, 400, 1, 20, 0);
        finish_tag(file_set, TAG_FILE_SET, 10, 512);

        let mut reader = UdfReader::mount(disc).unwrap();
        assert_eq!(reader.find(&[]), Err(UdfError::InvalidLength));
    }

    #[test]
    fn production_crc_matches_the_published_check_vector() {
        assert_eq!(descriptor_crc(b"123456789"), 0x31c3);
    }

    fn sector_mut(disc: &mut MemoryDisc, lba: u32) -> &mut [u8] {
        let start = usize::try_from(lba).unwrap() * SECTOR_BYTES;
        &mut disc.bytes[start..start + SECTOR_BYTES]
    }

    fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
        bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }

    fn put_long_ad(bytes: &mut [u8], offset: usize, length: u32, lbn: u32, partition: u16) {
        put_u32(bytes, offset, length);
        put_u32(bytes, offset + 4, lbn);
        put_u16(bytes, offset + 8, partition);
    }

    fn put_file_entry(
        disc: &mut MemoryDisc,
        entry_lbn: u32,
        file_type: u8,
        information_length: u64,
        extent_length: u32,
        extent_lbn: u32,
    ) {
        let entry = sector_mut(disc, PARTITION_START + entry_lbn);
        put_u16(entry, 20, 4);
        entry[27] = file_type;
        put_u16(entry, 34, 0);
        put_u64(entry, 56, information_length);
        put_u32(entry, 168, 0);
        put_u32(entry, 172, 8);
        put_u32(entry, 176, extent_length);
        put_u32(entry, 180, extent_lbn);
        finish_tag(entry, TAG_FILE_ENTRY, entry_lbn, 184);
    }

    fn put_fid(
        disc: &mut MemoryDisc,
        directory_lbn: u32,
        offset: usize,
        name: &str,
        entry_lbn: u32,
        directory: bool,
    ) {
        let encoded_name_len = name.len() + 1;
        let unpadded = 38 + encoded_name_len;
        let record_len = (unpadded + 3) & !3;
        let mut fid = vec![0; record_len];
        fid[18] = if directory { FID_DIRECTORY } else { 0 };
        fid[19] = u8::try_from(encoded_name_len).unwrap();
        put_long_ad(&mut fid, 20, DVD_SECTOR_SIZE, entry_lbn, 0);
        put_u16(&mut fid, 36, 0);
        fid[38] = 8;
        fid[39..39 + name.len()].copy_from_slice(name.as_bytes());
        let tag_lbn = directory_lbn + u32::try_from(offset / SECTOR_BYTES).unwrap();
        finish_tag(&mut fid, TAG_FILE_IDENTIFIER, tag_lbn, unpadded);
        let start =
            usize::try_from(PARTITION_START + directory_lbn).unwrap() * SECTOR_BYTES + offset;
        disc.bytes[start..start + record_len].copy_from_slice(&fid);
    }

    fn finish_tag(bytes: &mut [u8], tag_id: u16, location: u32, descriptor_len: usize) {
        put_u16(bytes, 0, tag_id);
        put_u16(bytes, 2, 2);
        bytes[4] = 0;
        bytes[5] = 0;
        put_u16(bytes, 6, 1);
        let crc_len = descriptor_len - 16;
        put_u16(bytes, 10, u16::try_from(crc_len).unwrap());
        put_u32(bytes, 12, location);
        let crc = fixture_crc(&bytes[16..descriptor_len]);
        put_u16(bytes, 8, crc);
        bytes[4] = bytes
            .iter()
            .take(16)
            .enumerate()
            .filter(|(index, _)| *index != 4)
            .fold(0_u8, |sum, (_, byte)| sum.wrapping_add(*byte));
    }

    fn fixture_crc(bytes: &[u8]) -> u16 {
        let mut remainder = 0_u16;
        for &byte in bytes {
            remainder ^= u16::from(byte) << 8;
            for _ in 0..8 {
                remainder = if remainder & 0x8000 != 0 {
                    (remainder << 1) ^ 0x1021
                } else {
                    remainder << 1
                };
            }
        }
        remainder
    }
}
