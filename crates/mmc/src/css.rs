//! MMC-4 rev 5 §§6.27, 6.33, 6.40. CSS lineage: docs/CSS.md.
use crate::block::execute_exact;
use crate::{Cdb, DataDirection, MmcDeviceError, MmcRequest, MmcTransport};
use dvd_p4_css::{AuthKind, Key, authenticate};

/// Malformed CSS command parameter or response.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CssWireError {
    /// AGID is not in 0..4.
    Agid,
    /// Response length, header, or reserved field is invalid.
    Response,
}

/// REPORT KEY data types for CSS. Region writes are deliberately absent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ReportKey {
    /// Allocate a grant.
    Agid = 0,
    /// Read drive nonce.
    Challenge = 1,
    /// Read KEY1.
    Key1 = 2,
    /// Read sector title key.
    Title = 4,
    /// Read authentication success.
    Asf = 5,
    /// Read region settings.
    Rpc = 8,
    /// Release this grant.
    Invalidate = 63,
}
impl ReportKey {
    /// Exact allocation length for this response.
    #[must_use]
    pub const fn response_len(self) -> u16 {
        match self {
            Self::Agid | Self::Asf | Self::Rpc => 8,
            Self::Challenge => 16,
            Self::Key1 | Self::Title => 12,
            Self::Invalidate => 0,
        }
    }
}
/// Creates a checked CSS REPORT KEY CDB. Only Title uses the LBA field.
/// # Errors
/// Rejects invalid AGIDs, or AGIDs in reserved fields.
pub fn report_key(kind: ReportKey, agid: u8, lba: u32) -> Result<Cdb, CssWireError> {
    if agid > 3 || (matches!(kind, ReportKey::Agid | ReportKey::Asf | ReportKey::Rpc) && agid != 0)
    {
        return Err(CssWireError::Agid);
    }
    if kind != ReportKey::Title && lba != 0 {
        return Err(CssWireError::Response);
    }
    let mut c = [0; 12];
    c[0] = 0xa4;
    c[2..6].copy_from_slice(&lba.to_be_bytes());
    c[8..10].copy_from_slice(&kind.response_len().to_be_bytes());
    c[10] = agid << 6 | kind as u8;
    Cdb::new(&c).map_err(|_| CssWireError::Response)
}
/// SEND KEY parameter type.
#[derive(Clone, Copy, Debug)]
pub enum SendKey {
    /// Ten-byte host challenge.
    Challenge,
    /// Five-byte KEY2.
    Key2,
}
/// Creates a checked SEND KEY CDB with the fixed parameter list length.
/// # Errors
/// Rejects AGIDs outside 0..4.
pub fn send_key(kind: SendKey, agid: u8) -> Result<Cdb, CssWireError> {
    if agid > 3 {
        return Err(CssWireError::Agid);
    }
    let (format, len) = match kind {
        SendKey::Challenge => (1, 16_u16),
        SendKey::Key2 => (3, 12),
    };
    let mut c = [0; 12];
    c[0] = 0xa3;
    c[8..10].copy_from_slice(&len.to_be_bytes());
    c[10] = agid << 6 | format;
    Cdb::new(&c).map_err(|_| CssWireError::Response)
}
/// DVD structures needed for CSS.
#[derive(Clone, Copy, Debug)]
pub enum DiscStructure {
    /// Copyright and region information.
    Copyright,
    /// Bus-obfuscated disc-key block.
    DiscKey,
}
/// Creates a checked READ DISC STRUCTURE CDB for layer zero.
/// # Errors
/// Rejects invalid or reserved AGIDs.
pub fn read_disc_structure(kind: DiscStructure, agid: u8) -> Result<Cdb, CssWireError> {
    if agid > 3 || matches!(kind, DiscStructure::Copyright) && agid != 0 {
        return Err(CssWireError::Agid);
    }
    let (format, len) = match kind {
        DiscStructure::Copyright => (1, 8_u16),
        DiscStructure::DiscKey => (2, 2052),
    };
    let mut c = [0; 12];
    c[0] = 0xad;
    c[7] = format;
    c[8..10].copy_from_slice(&len.to_be_bytes());
    c[10] = agid << 6;
    Cdb::new(&c).map_err(|_| CssWireError::Response)
}
fn header(bytes: &[u8], len: usize) -> Result<(), CssWireError> {
    if bytes.len() != len
        || usize::from(u16::from_be_bytes([bytes[0], bytes[1]])) + 2 != len
        || bytes[2..4] != [0, 0]
    {
        return Err(CssWireError::Response);
    }
    Ok(())
}
/// Parsed drive authentication response in cipher byte order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyResponse {
    /// Allocated grant.
    Agid(u8),
    /// Drive challenge.
    Challenge([u8; 10]),
    /// KEY1.
    Key1(Key),
    /// Copyright flags and encrypted title key (wire order).
    Title {
        /// `CPR_MAI` flags.
        flags: u8,
        /// Bus-obfuscated key, in wire order.
        key: Key,
    },
    /// Authentication success flag.
    Asf(bool),
    /// Read-only RPC state.
    Rpc {
        /// Region type.
        state: u8,
        /// Prohibited regions.
        mask: u8,
        /// RPC scheme.
        scheme: u8,
    },
    /// No data.
    Invalidated,
}
impl KeyResponse {
    /// Parses a complete fixed-length REPORT KEY response.
    /// # Errors
    /// Rejects truncated, overlong, or malformed headers and reserved bits.
    pub fn parse(kind: ReportKey, bytes: &[u8]) -> Result<Self, CssWireError> {
        if kind == ReportKey::Invalidate {
            return if bytes.is_empty() {
                Ok(Self::Invalidated)
            } else {
                Err(CssWireError::Response)
            };
        }
        header(bytes, usize::from(kind.response_len()))?;
        let invalid = || Err(CssWireError::Response);
        match kind {
            ReportKey::Agid => {
                if bytes[4..7] != [0; 3] || bytes[7] & 0x3f != 0 {
                    return invalid();
                }
                Ok(Self::Agid(bytes[7] >> 6))
            }
            ReportKey::Asf => {
                if bytes[4..7] != [0; 3] || bytes[7] & !1 != 0 {
                    return invalid();
                }
                Ok(Self::Asf(bytes[7] & 1 != 0))
            }
            ReportKey::Challenge => {
                if bytes[14..] != [0; 2] {
                    return invalid();
                }
                let nonce: [u8; 10] = bytes[4..14]
                    .try_into()
                    .map_err(|_| CssWireError::Response)?;
                Ok(Self::Challenge(nonce))
            }
            ReportKey::Key1 => {
                if bytes[9..] != [0; 3] {
                    return invalid();
                }
                let key: Key = bytes[4..9].try_into().map_err(|_| CssWireError::Response)?;
                Ok(Self::Key1(key))
            }
            ReportKey::Title => {
                if bytes[10..] != [0; 2] {
                    return invalid();
                }
                Ok(Self::Title {
                    flags: bytes[4],
                    key: bytes[5..10]
                        .try_into()
                        .map_err(|_| CssWireError::Response)?,
                })
            }
            ReportKey::Rpc => {
                if bytes[7] != 0 || bytes[6] > 1 {
                    return invalid();
                }
                Ok(Self::Rpc {
                    state: bytes[4] >> 6,
                    mask: bytes[5],
                    scheme: bytes[6],
                })
            }
            ReportKey::Invalidate => unreachable!(),
        }
    }
}
/// Copyright information from the lead-in.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Copyright {
    /// Protection system: zero clear, one CSS/CPPM, two CPRM.
    pub protection: u8,
    /// Mask of forbidden regions.
    pub region_mask: u8,
}

/// Selects one enabled software-player region from forbidden disc/drive masks.
/// An RPC-2 drive with no current region is reported as a region failure.
/// This read-only operation does not consume a region-change allowance.
/// Sources: MMC-4 r5 §§6.27.3.2, 6.33.3.6; `DVDInfo` SPRM 20.
/// # Errors
/// Reports malformed responses, command failures, or incompatible regions.
pub fn player_region<T: MmcTransport>(
    t: &mut T,
    preferred: u8,
) -> Result<u8, MmcDeviceError<T::Error>> {
    let mut bytes = [0; 8];
    execute_exact(
        t,
        request(
            read_disc_structure(DiscStructure::Copyright, 0).map_err(wire)?,
            DataDirection::FromDrive,
            8,
        ),
        &mut bytes,
    )?;
    let disc = Copyright::parse(&bytes).map_err(wire)?;
    let KeyResponse::Rpc {
        state,
        mask,
        scheme,
    } = report(t, ReportKey::Rpc, 0, 0, &mut bytes)?
    else {
        return Err(MmcDeviceError::CssResponse);
    };
    let mut allowed = !disc.region_mask;
    if scheme == 1 {
        if state == 0 {
            return Err(MmcDeviceError::CssRegion);
        }
        allowed &= !mask;
    }
    if allowed == 0 {
        return Err(MmcDeviceError::CssRegion);
    }
    let preference = allowed & preferred;
    let selected = if preference == 0 { allowed } else { preference };
    Ok(1 << selected.trailing_zeros())
}
impl Copyright {
    /// Parses an exact copyright structure response.
    /// # Errors
    /// Rejects malformed headers, reserved bytes, and unknown systems.
    pub fn parse(bytes: &[u8]) -> Result<Self, CssWireError> {
        header(bytes, 8)?;
        if bytes[6..] != [0, 0] || bytes[4] > 2 {
            return Err(CssWireError::Response);
        }
        Ok(Self {
            protection: bytes[4],
            region_mask: bytes[5],
        })
    }
}
/// Parses the exact bus-obfuscated disc-key structure.
/// # Errors
/// Rejects incomplete or malformed structure responses.
pub fn disc_key_block(bytes: &[u8]) -> Result<&[u8; 2048], CssWireError> {
    header(bytes, 2052)?;
    bytes[4..].try_into().map_err(|_| CssWireError::Response)
}

fn request(cdb: Cdb, direction: DataDirection, len: u32) -> MmcRequest {
    MmcRequest::new(cdb, direction, len, 5_000)
}
fn wire<E>(_: CssWireError) -> MmcDeviceError<E> {
    MmcDeviceError::CssResponse
}
fn report<T: MmcTransport>(
    t: &mut T,
    kind: ReportKey,
    agid: u8,
    lba: u32,
    data: &mut [u8],
) -> Result<KeyResponse, MmcDeviceError<T::Error>> {
    execute_exact(
        t,
        request(
            report_key(kind, agid, lba).map_err(wire)?,
            if data.is_empty() {
                DataDirection::None
            } else {
                DataDirection::FromDrive
            },
            u32::from(kind.response_len()),
        ),
        data,
    )?;
    KeyResponse::parse(kind, data).map_err(wire)
}
/// Executes a bounded disc-key exchange and releases its AGID.
/// READ DISC STRUCTURE completes this exchange. Title keys need a fresh
/// bus-key exchange (Study §§3.1–3.2; MMC-4 §6.33.3.4).
/// # Errors
/// Reports transport, authentication, response, and cleanup failures.
pub fn with_session<T: MmcTransport, R>(
    t: &mut T,
    nonce: &[u8; 10],
    operation: impl FnOnce(&mut T, u8, Key, &[u8; 2048]) -> Result<R, MmcDeviceError<T::Error>>,
) -> Result<R, MmcDeviceError<T::Error>> {
    with_bus_session(t, nonce, |t, agid, bus| {
        let mut block = [0; 2052];
        execute_exact(
            t,
            request(
                read_disc_structure(DiscStructure::DiscKey, agid).map_err(wire)?,
                DataDirection::FromDrive,
                2052,
            ),
            &mut block,
        )?;
        disc_key_block(&block).map_err(wire)?;
        for (i, value) in block[4..].iter_mut().enumerate() {
            *value ^= bus[i % 5];
        }
        if report(t, ReportKey::Asf, 0, 0, &mut [0; 8])? != KeyResponse::Asf(true) {
            return Err(MmcDeviceError::CssAuthentication);
        }
        operation(
            t,
            agid,
            bus,
            block[4..]
                .try_into()
                .map_err(|_| MmcDeviceError::CssResponse)?,
        )
    })
}

/// Retrieves a title key in a fresh bus-key exchange, then releases its AGID.
/// # Errors
/// Reports authentication, protection, region, response, and cleanup failures.
pub fn with_title_session<T: MmcTransport>(
    t: &mut T,
    nonce: &[u8; 10],
    disc: Key,
    lba: u32,
) -> Result<Key, MmcDeviceError<T::Error>> {
    with_bus_session(t, nonce, |t, agid, bus| title_key(t, agid, bus, disc, lba))
}

fn with_bus_session<T: MmcTransport, R>(
    t: &mut T,
    nonce: &[u8; 10],
    operation: impl FnOnce(&mut T, u8, Key) -> Result<R, MmcDeviceError<T::Error>>,
) -> Result<R, MmcDeviceError<T::Error>> {
    let KeyResponse::Agid(agid) = report(t, ReportKey::Agid, 0, 0, &mut [0; 8])? else {
        return Err(MmcDeviceError::CssResponse);
    };
    let result = (|| {
        let mut challenge = [0; 16];
        challenge[1] = 14;
        challenge[4..14].copy_from_slice(nonce);
        execute_exact(
            t,
            request(
                send_key(SendKey::Challenge, agid).map_err(wire)?,
                DataDirection::ToDrive,
                16,
            ),
            &mut challenge,
        )?;
        let KeyResponse::Key1(key1) = report(t, ReportKey::Key1, agid, 0, &mut [0; 12])? else {
            return Err(MmcDeviceError::CssResponse);
        };
        let variant = (0..32)
            .find(|&v| authenticate(AuthKind::Key1, v, nonce) == Ok(key1))
            .ok_or(MmcDeviceError::CssAuthentication)?;
        let KeyResponse::Challenge(drive_nonce) =
            report(t, ReportKey::Challenge, agid, 0, &mut [0; 16])?
        else {
            return Err(MmcDeviceError::CssResponse);
        };
        let key2 = authenticate(AuthKind::Key2, variant, &drive_nonce)
            .map_err(|_| MmcDeviceError::CssAuthentication)?;
        let mut payload = [0; 12];
        payload[1] = 10;
        payload[4..9].copy_from_slice(&key2);
        execute_exact(
            t,
            request(
                send_key(SendKey::Key2, agid).map_err(wire)?,
                DataDirection::ToDrive,
                12,
            ),
            &mut payload,
        )?;
        let mut bus_nonce = [0; 10];
        bus_nonce[..5].copy_from_slice(&key1);
        bus_nonce[5..].copy_from_slice(&key2);
        let bus = authenticate(AuthKind::Bus, variant, &bus_nonce)
            .map_err(|_| MmcDeviceError::CssAuthentication)?;
        operation(t, agid, bus)
    })();
    let cleanup = report(t, ReportKey::Invalidate, agid, 0, &mut []);
    match result {
        Err(error) => Err(error),
        Ok(value) => {
            cleanup?;
            Ok(value)
        }
    }
}
/// Retrieves a clear title key from an authenticated drive and a clear disc key.
/// # Errors
/// Rejects unsupported protection modes and malformed title responses.
pub fn title_key<T: MmcTransport>(
    t: &mut T,
    agid: u8,
    bus: Key,
    disc: Key,
    lba: u32,
) -> Result<Key, MmcDeviceError<T::Error>> {
    let KeyResponse::Title { flags, key } = report(t, ReportKey::Title, agid, lba, &mut [0; 12])?
    else {
        return Err(MmcDeviceError::CssResponse);
    };
    if flags & 0xc0 != 0xc0 || flags & 15 != 0 {
        return Err(MmcDeviceError::CssProtection);
    }
    let encrypted = core::array::from_fn(|i| key[i] ^ bus[i]);
    Ok(dvd_p4_css::decrypt_title_key(disc, encrypted))
}
