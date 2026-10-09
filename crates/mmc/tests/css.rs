use dvd_p4_media_io::BlockDevice;
use dvd_p4_mmc::css::{self, KeyResponse, ReportKey};
use dvd_p4_mmc::{
    DvdMmcDevice, MmcCompletion, MmcDeviceError, MmcRequest, MmcTransport, SenseData,
};
use std::collections::VecDeque;

const EXCHANGE: &[u8; 40] = include_bytes!("../../css/tests/fixtures/exchange.bin");
struct Reply {
    opcode: u8,
    format: u8,
    data: Vec<u8>,
    failure: Option<u8>,
}
struct Drive {
    replies: VecDeque<Reply>,
    calls: usize,
    generation: u64,
}
fn good() -> MmcCompletion {
    MmcCompletion {
        scsi_status: 0,
        host_status: 0,
        driver_status: 0,
        residual: 0,
        duration_ms: 1,
        sense: SenseData::EMPTY,
    }
}
impl MmcTransport for Drive {
    type Error = ();
    fn css_media_generation(&self) -> u64 {
        self.generation
    }
    fn execute(&mut self, r: MmcRequest, data: &mut [u8]) -> Result<MmcCompletion, ()> {
        self.calls += 1;
        let reply = self.replies.pop_front().ok_or(())?;
        let c = r.cdb.as_bytes();
        assert_eq!(c[0], reply.opcode);
        assert!(r.timeout_ms <= 30_000);
        if matches!(c[0], 0xa3 | 0xa4) {
            assert_eq!(c[10] & 63, reply.format);
        }
        if c[0] == 0xad {
            assert_eq!(c[7], reply.format);
        }
        assert_eq!(data.len(), reply.data.len());
        if c[0] == 0xa3 {
            assert_eq!(data, reply.data);
        } else {
            data.copy_from_slice(&reply.data);
        }
        if let Some(qualifier) = reply.failure {
            let mut sense = [0; 18];
            sense[0] = 0x70;
            sense[2] = 5;
            sense[7] = 10;
            sense[12] = 0x6f;
            sense[13] = qualifier;
            return Ok(MmcCompletion {
                scsi_status: 2,
                sense: SenseData::new(&sense).unwrap(),
                ..good()
            });
        }
        Ok(good())
    }
}
fn packet(payload: &[u8], size: usize) -> Vec<u8> {
    let mut p = vec![0; size];
    p[..2].copy_from_slice(&u16::try_from(size - 2).unwrap().to_be_bytes());
    p[4..4 + payload.len()].copy_from_slice(payload);
    p
}
fn reply(opcode: u8, format: u8, data: Vec<u8>) -> Reply {
    Reply {
        opcode,
        format,
        data,
        failure: None,
    }
}
fn handshake() -> VecDeque<Reply> {
    let nonce = EXCHANGE[..10].to_vec();
    let key1 = EXCHANGE[20..25].to_vec();
    let drive_nonce = EXCHANGE[10..20].to_vec();
    let key2 = EXCHANGE[25..30].to_vec();
    let mut block = include_bytes!("../../css/tests/fixtures/disc.bin").to_vec();
    for (i, v) in block.iter_mut().enumerate() {
        *v ^= EXCHANGE[30 + i % 5];
    }
    VecDeque::from([
        reply(0xa4, 0, packet(&[0, 0, 0, 0x80], 8)),
        reply(0xa3, 1, packet(&nonce, 16)),
        reply(0xa4, 2, packet(&key1, 12)),
        reply(0xa4, 1, packet(&drive_nonce, 16)),
        reply(0xa3, 3, packet(&key2, 12)),
        reply(0xad, 2, packet(&block, 2052)),
        reply(0xa4, 5, packet(&[0, 0, 0, 1], 8)),
    ])
}
fn probe() -> VecDeque<Reply> {
    let mut inquiry = vec![0; 36];
    inquiry[0] = 5;
    inquiry[1] = 0x80;
    VecDeque::from([
        reply(0x12, 0, inquiry),
        reply(0, 0, vec![]),
        reply(0x25, 0, vec![0, 0, 3, 0xff, 0, 0, 8, 0]),
    ])
}
#[test]
fn drive_authentication_uses_independent_exchange_and_cleans_grant() {
    let mut replies = handshake();
    replies.push_back(reply(0xa4, 63, vec![]));
    let mut drive = Drive {
        replies,
        calls: 0,
        generation: 0,
    };
    css::with_session(
        &mut drive,
        EXCHANGE[..10].try_into().unwrap(),
        |_, agid, bus, block| {
            assert_eq!(agid, 2);
            assert_eq!(bus, EXCHANGE[30..35]);
            assert_eq!(block, include_bytes!("../../css/tests/fixtures/disc.bin"));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(drive.calls, 8);
    assert!(drive.replies.is_empty());
}
#[test]
fn title_exchange_uses_bus_state_and_releases_on_each_failure() {
    for failure in [None, Some(5)] {
        let mut replies = handshake();
        replies.truncate(5);
        let mut title = vec![0xf0];
        title.extend((0..5).map(|i| EXCHANGE[35 + i] ^ EXCHANGE[30 + i]));
        replies.push_back(reply(0xa4, 4, packet(&title, 12)));
        if let Some(stage) = failure {
            replies.truncate(stage + 1);
            replies[stage].failure = Some(0);
        }
        replies.push_back(reply(0xa4, 63, vec![]));
        let mut drive = Drive {
            replies,
            calls: 0,
            generation: 0,
        };
        let result = css::with_title_session(
            &mut drive,
            EXCHANGE[..10].try_into().unwrap(),
            [0x19, 0x28, 0x37, 0x46, 0x55],
            200,
        );
        if failure.is_some() {
            assert_eq!(result, Err(MmcDeviceError::CssAuthentication));
        } else {
            assert_eq!(result.unwrap(), [0x12, 0x34, 0x56, 0x78, 0x9a]);
        }
        assert!(drive.replies.is_empty());
    }
}

#[test]
fn failures_at_each_stage_release_only_the_allocated_grant() {
    for failed in 1..7 {
        let mut replies = handshake();
        replies.truncate(failed + 1);
        replies[failed].failure = Some(0);
        replies.push_back(reply(0xa4, 63, vec![]));
        let mut drive = Drive {
            replies,
            calls: 0,
            generation: 0,
        };
        assert_eq!(
            css::with_session(
                &mut drive,
                EXCHANGE[..10].try_into().unwrap(),
                |_, _, _, _| Ok(())
            ),
            Err(MmcDeviceError::CssAuthentication)
        );
        assert!(drive.replies.is_empty());
        assert_eq!(drive.calls, failed + 2);
    }
    let mut replies = handshake();
    replies.truncate(1);
    replies[0].failure = Some(0);
    let mut drive = Drive {
        replies,
        calls: 0,
        generation: 0,
    };
    assert!(
        css::with_session(
            &mut drive,
            EXCHANGE[..10].try_into().unwrap(),
            |_, _, _, _| Ok(())
        )
        .is_err()
    );
    assert_eq!(drive.calls, 1);
}
#[test]
fn malformed_response_failed_asf_region_and_cleanup_are_reported() {
    for (stage, mutate) in [(2, 0), (6, 1), (7, 2)] {
        let mut replies = handshake();
        replies.push_back(reply(0xa4, 63, vec![]));
        if mutate < 2 {
            replies.truncate(stage + 1);
            replies.push_back(reply(0xa4, 63, vec![]));
        }
        match mutate {
            0 => replies[stage].data[0] = 1,
            1 => replies[stage].data[7] = 0,
            _ => replies[stage].failure = Some(4),
        }
        let mut drive = Drive {
            replies,
            calls: 0,
            generation: 0,
        };
        let error = css::with_session(
            &mut drive,
            EXCHANGE[..10].try_into().unwrap(),
            |_, _, _, _| Ok(()),
        )
        .unwrap_err();
        assert_eq!(
            error,
            match mutate {
                0 => MmcDeviceError::CssResponse,
                1 => MmcDeviceError::CssAuthentication,
                _ => MmcDeviceError::CssRegion,
            }
        );
        assert!(drive.replies.is_empty());
    }
}
#[test]
fn player_key_acquisition_and_title_query_decrypt_a_sector() {
    let mut replies = probe();
    replies.push_back(reply(
        0xa8,
        0,
        include_bytes!("../../css/tests/fixtures/sector.css").to_vec(),
    ));
    replies.extend(handshake());
    replies.push_back(reply(0xa4, 63, vec![]));
    let mut title_exchange = handshake();
    title_exchange.truncate(5);
    replies.extend(title_exchange);
    let mut title = vec![0xf0];
    title.extend((0..5).map(|i| EXCHANGE[35 + i] ^ EXCHANGE[30 + i]));
    replies.push_back(reply(0xa4, 4, packet(&title, 12)));
    replies.push_back(reply(0xa4, 63, vec![]));
    replies.push_back(reply(
        0xa8,
        0,
        include_bytes!("../../css/tests/fixtures/sector.css").to_vec(),
    ));
    let mut drive = DvdMmcDevice::probe(Drive {
        replies,
        calls: 0,
        generation: 0,
    })
    .unwrap();
    drive.configure_css("", None, Some("a1b2c3d4e5")).unwrap();
    let mut sector = [0; 2048];
    drive.read_exact_blocks(200, &mut sector).unwrap();
    assert_eq!(
        sector,
        *include_bytes!("../../css/tests/fixtures/sector.clear")
    );
    drive.read_exact_blocks(200, &mut sector).unwrap();
    assert_eq!(
        sector,
        *include_bytes!("../../css/tests/fixtures/sector.clear")
    );
    assert!(drive.into_inner().replies.is_empty());
}

#[test]
fn title_set_key_covers_only_registered_extents_and_expires_on_change() {
    let encrypted = include_bytes!("../../css/tests/fixtures/sector.css");
    let mut replies = probe();
    replies.push_back(reply(0xa8, 0, encrypted.to_vec()));
    replies.extend(handshake());
    replies.push_back(reply(0xa4, 63, vec![]));
    let mut title_exchange = handshake();
    title_exchange.truncate(5);
    replies.extend(title_exchange);
    let mut title = vec![0xf0];
    title.extend((0..5).map(|i| EXCHANGE[35 + i] ^ EXCHANGE[30 + i]));
    replies.push_back(reply(0xa4, 4, packet(&title, 12)));
    replies.push_back(reply(0xa4, 63, vec![]));
    for _ in 0..3 {
        replies.push_back(reply(0xa8, 0, encrypted.to_vec()));
    }
    let mut drive = DvdMmcDevice::probe(Drive {
        replies,
        calls: 0,
        generation: 0,
    })
    .unwrap();
    drive.configure_css("", None, Some("a1b2c3d4e5")).unwrap();
    drive.set_css_scope(1, &[(200, 203), (900, 902)]).unwrap();
    let mut sector = [0; 2048];
    drive.read_exact_blocks(200, &mut sector).unwrap();
    let calls = drive.transport_mut().calls;
    assert!(drive.set_css_scope(1, &[(200, 204), (202, 203)]).is_err());
    for lba in [901, 201] {
        drive.read_exact_blocks(lba, &mut sector).unwrap();
        assert_eq!(
            sector,
            *include_bytes!("../../css/tests/fixtures/sector.clear")
        );
    }
    assert_eq!(drive.transport_mut().calls, calls + 2);
    drive.transport_mut().generation = 1;
    assert_eq!(
        drive.read_exact_blocks(201, &mut sector),
        Err(MmcDeviceError::Transport(()))
    );
    assert_eq!(drive.transport_mut().calls, calls + 4);
}

#[test]
fn scope_rejects_gaps_other_title_sets_and_out_of_disc_intervals() {
    let mut drive = DvdMmcDevice::probe(Drive {
        replies: probe(),
        calls: 0,
        generation: 0,
    })
    .unwrap();
    assert!(drive.set_css_scope(100, &[(200, 201)]).is_err());
    assert!(drive.set_css_scope(1, &[]).is_err());
    assert!(drive.set_css_scope(1, &[(200, 200)]).is_err());
    assert!(drive.set_css_scope(1, &[(1023, 1025)]).is_err());
    drive.set_css_scope(1, &[(200, 203), (900, 902)]).unwrap();
    // No scope grants a key until authentication succeeds.
    for lba in [200, 205, 900] {
        let mut sector = *include_bytes!("../../css/tests/fixtures/sector.css");
        assert!(matches!(
            drive.complete_read(lba, &mut sector, good()),
            Err(MmcDeviceError::Transport(()))
        ));
    }
    drive.set_css_scope(2, &[(200, 203)]).unwrap();
    let mut sector = *include_bytes!("../../css/tests/fixtures/sector.css");
    assert!(matches!(
        drive.complete_read(200, &mut sector, good()),
        Err(MmcDeviceError::Transport(()))
    ));
}
#[test]
fn supplied_ranges_cover_seek_and_preroll_and_expire_on_generation_change() {
    let mut replies = probe();
    for _ in 0..4 {
        replies.push_back(reply(
            0xa8,
            0,
            include_bytes!("../../css/tests/fixtures/sector.css").to_vec(),
        ));
    }
    let mut drive = DvdMmcDevice::probe(Drive {
        replies,
        calls: 0,
        generation: 0,
    })
    .unwrap();
    drive
        .configure_css("200-203:123456789a", None, None)
        .unwrap();
    let mut sector = [0; 2048];
    for lba in [202, 200, 201] {
        drive.read_exact_blocks(lba, &mut sector).unwrap();
        assert_eq!(
            sector,
            *include_bytes!("../../css/tests/fixtures/sector.clear")
        );
    }
    drive.transport_mut().generation = 1;
    assert_eq!(
        drive.read_exact_blocks(200, &mut sector),
        Err(MmcDeviceError::Transport(()))
    );
}
#[test]
fn checked_commands_and_parsers_reject_invalid_data() {
    assert_eq!(
        css::report_key(ReportKey::Title, 2, 0x1234_5678)
            .unwrap()
            .as_bytes(),
        &[0xa4, 0, 0x12, 0x34, 0x56, 0x78, 0, 0, 0, 12, 0x84, 0]
    );
    assert!(css::report_key(ReportKey::Key1, 4, 0).is_err());
    assert!(css::report_key(ReportKey::Asf, 1, 0).is_err());
    for kind in [
        ReportKey::Agid,
        ReportKey::Challenge,
        ReportKey::Key1,
        ReportKey::Title,
        ReportKey::Asf,
        ReportKey::Rpc,
    ] {
        let response = packet(&[], usize::from(kind.response_len()));
        for len in 0..response.len() {
            assert!(KeyResponse::parse(kind, &response[..len]).is_err());
        }
        let mut oversized = response.clone();
        oversized.push(0);
        assert!(KeyResponse::parse(kind, &oversized).is_err());
    }
    assert_eq!(
        css::Copyright::parse(&packet(&[1, 0xfe], 8))
            .unwrap()
            .region_mask,
        0xfe
    );
    assert!(css::disc_key_block(&[0; 2052]).is_err());
}

#[test]
fn region_selection_is_read_only_and_honours_enforcing_drives() {
    // Literal MMC masks: zero bits permit a region. State 1 means region set.
    for (disc, state, mask, scheme, preferred, expected) in [
        (0xfe, 1, 0xfe, 1, 1, Ok(1)),
        (0xfd, 1, 0xfd, 1, 1, Ok(2)),
        (0xfc, 1, 0xfd, 1, 1, Ok(2)),
        (0xfd, 0, 0xff, 0, 1, Ok(2)),
        (0, 1, 0xf7, 1, 1, Ok(8)),
        (0xfd, 1, 0xfe, 1, 1, Err(MmcDeviceError::CssRegion)),
        (0xfe, 0, 0xff, 1, 1, Err(MmcDeviceError::CssRegion)),
        (0xff, 0, 0xff, 0, 1, Err(MmcDeviceError::CssRegion)),
    ] {
        let mut drive = Drive {
            replies: VecDeque::from([
                reply(0xad, 1, packet(&[1, disc], 8)),
                reply(0xa4, 8, packet(&[state << 6, mask, scheme, 0], 8)),
            ]),
            calls: 0,
            generation: 0,
        };
        assert_eq!(css::player_region(&mut drive, preferred), expected);
        assert_eq!(drive.calls, 2);
        assert!(drive.replies.is_empty());
    }
}

#[test]
fn external_read_completion_decrypts_before_demux() {
    use dvd_p4_mpeg_ps::{Event, ProgramStreamParser, Status};
    let mut drive = DvdMmcDevice::probe(Drive {
        replies: probe(),
        calls: 0,
        generation: 0,
    })
    .unwrap();
    drive
        .configure_css("200-203:123456789a", None, None)
        .unwrap();
    for lba in [202, 200, 201] {
        let mut sector = *include_bytes!("../../css/tests/fixtures/sector.css");
        drive.complete_read(lba, &mut sector, good()).unwrap();
        let mut scratch = [0; 2048];
        let mut parser = ProgramStreamParser::new(&mut scratch);
        let progress = parser.push(&sector);
        assert_eq!(progress.status, Status::Event(Event::Pack { scr_27mhz: 0 }));
        let consumed = progress.consumed;
        let progress = parser.push(&sector[consumed..]);
        let Status::Event(Event::Video { payload, .. }) = progress.status else {
            panic!("expected clear video packet");
        };
        assert_eq!(
            payload,
            &include_bytes!("../../css/tests/fixtures/sector.clear")[23..]
        );
        parser.finish().unwrap();
    }
    let mut sector = *include_bytes!("../../css/tests/fixtures/sector.css");
    assert!(
        drive
            .complete_read(
                200,
                &mut sector,
                MmcCompletion {
                    residual: 1,
                    ..good()
                }
            )
            .is_err()
    );
    assert_eq!(
        sector,
        *include_bytes!("../../css/tests/fixtures/sector.css")
    );
}

#[test]
fn reset_and_descriptor_unit_attention_discard_keys() {
    let mut drive = DvdMmcDevice::probe(Drive {
        replies: probe(),
        calls: 0,
        generation: 0,
    })
    .unwrap();
    drive
        .configure_css("200-203:123456789a", Some("1928374655"), Some("a1b2c3d4e5"))
        .unwrap();
    let debug = format!("{drive:?}");
    assert!(!debug.contains("disc_key"));
    assert!(!debug.contains("player_key"));
    let mut sector = *include_bytes!("../../css/tests/fixtures/sector.css");
    let completion = MmcCompletion {
        scsi_status: 2,
        sense: SenseData::new(&[0x72, 6, 0x29, 0]).unwrap(),
        ..good()
    };
    assert!(drive.complete_read(200, &mut sector, completion).is_err());
    assert_eq!(
        drive.complete_read(200, &mut sector, good()),
        Err(MmcDeviceError::Transport(()))
    );
    drive
        .configure_css("200-203:123456789a", None, None)
        .unwrap();
    drive.invalidate_css(0);
    assert_eq!(
        drive.complete_read(200, &mut sector, good()),
        Err(MmcDeviceError::Transport(()))
    );
}

#[test]
fn locked_read_has_one_authentication_and_one_retry() {
    for retry_locked in [false, true] {
        let mut replies = probe();
        let mut locked = reply(0xa8, 0, vec![0; 2048]);
        locked.failure = Some(3);
        replies.push_back(locked);
        replies.extend(handshake());
        replies.push_back(reply(0xa4, 63, vec![]));
        let mut retry = reply(
            0xa8,
            0,
            include_bytes!("../../css/tests/fixtures/sector.css").to_vec(),
        );
        if retry_locked {
            retry.failure = Some(3);
        }
        replies.push_back(retry);
        let mut drive = DvdMmcDevice::probe(Drive {
            replies,
            calls: 0,
            generation: 0,
        })
        .unwrap();
        drive
            .configure_css("200-203:123456789a", None, None)
            .unwrap();
        let mut sector = [0; 2048];
        let result = drive.read_exact_blocks(200, &mut sector);
        if retry_locked {
            assert_eq!(result, Err(MmcDeviceError::CssAuthentication));
        } else {
            result.unwrap();
            assert_eq!(
                sector,
                *include_bytes!("../../css/tests/fixtures/sector.clear")
            );
        }
        let transport = drive.into_inner();
        assert_eq!(transport.calls, 13);
        assert!(transport.replies.is_empty());
    }
}

#[test]
fn wrong_supplied_disc_key_fails_before_title_query_and_releases_session() {
    let mut replies = probe();
    replies.push_back(reply(
        0xa8,
        0,
        include_bytes!("../../css/tests/fixtures/sector.css").to_vec(),
    ));
    replies.extend(handshake());
    replies.push_back(reply(0xa4, 63, vec![]));
    let mut drive = DvdMmcDevice::probe(Drive {
        replies,
        calls: 0,
        generation: 0,
    })
    .unwrap();
    drive.configure_css("", Some("0000000000"), None).unwrap();
    assert_eq!(
        drive.read_exact_blocks(200, &mut [0; 2048]),
        Err(MmcDeviceError::CssDiscKey)
    );
    assert!(drive.into_inner().replies.is_empty());
}

#[test]
fn retained_authentication_keys_survive_device_borrows_only_within_generation_and_extents() {
    let encrypted = include_bytes!("../../css/tests/fixtures/sector.css");
    for generation in [0, 1] {
        let mut replies = probe();
        replies.push_back(reply(0xa8, 0, encrypted.to_vec()));
        replies.extend(handshake());
        replies.push_back(reply(0xa4, 63, vec![]));
        let mut title_exchange = handshake();
        title_exchange.truncate(5);
        replies.extend(title_exchange);
        let mut title = vec![0xf0];
        title.extend((0..5).map(|i| EXCHANGE[35 + i] ^ EXCHANGE[30 + i]));
        replies.push_back(reply(0xa4, 4, packet(&title, 12)));
        replies.push_back(reply(0xa4, 63, vec![]));
        replies.extend(probe());
        replies.push_back(reply(0xa8, 0, encrypted.to_vec()));
        let mut drive = DvdMmcDevice::probe(Drive {
            replies,
            calls: 0,
            generation: 0,
        })
        .unwrap();
        drive.configure_css("", None, Some("a1b2c3d4e5")).unwrap();
        drive.set_css_scope(1, &[(200, 203)]).unwrap();
        let mut sector = [0; 2048];
        drive.read_exact_blocks(200, &mut sector).unwrap();
        let (mut transport, cache) = drive.into_css_parts();
        let calls = transport.calls;
        transport.generation = generation;
        let mut drive = DvdMmcDevice::probe(transport).unwrap();
        assert_eq!(drive.restore_css_state(cache), generation == 0);
        if generation == 0 {
            drive.set_css_scope(1, &[(200, 203)]).unwrap();
            drive.read_exact_blocks(202, &mut sector).unwrap();
            assert_eq!(
                sector,
                *include_bytes!("../../css/tests/fixtures/sector.clear")
            );
            assert_eq!(
                drive.transport_mut().calls,
                calls + 4,
                "probe plus read, no authentication"
            );
            let mut outside = *encrypted;
            assert_eq!(
                drive.complete_read(300, &mut outside, good()),
                Err(MmcDeviceError::Transport(()))
            );
        } else {
            assert_eq!(
                drive.read_exact_blocks(202, &mut sector),
                Err(MmcDeviceError::Transport(()))
            );
            assert_eq!(sector, *encrypted);
        }
    }
}
