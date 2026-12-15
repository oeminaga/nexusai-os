//! Host tests for `src/drivers/dwc3_gadget_proto.rs` (2026-11-16, USB MTP
//! board transport plan 3 Task 5): the DWC3 device-mode register vocabulary,
//! TRB/event encodings, endpoint-command parameters and the EP0 three-stage
//! control state machine.  QEMU has no DWC3, so everything the driver can get
//! wrong without silicon is pinned here (values cross-checked against Linux
//! `drivers/usb/dwc3/{core,gadget}.h`).

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/drivers/dwc3_gadget_proto.rs"]
mod dwc3_gadget_proto;

use dwc3_gadget_proto::*;

#[test]
fn register_offsets_and_bits() {
    assert_eq!(DCFG, 0xC700);
    assert_eq!(DCTL, 0xC704);
    assert_eq!(DEVTEN, 0xC708);
    assert_eq!(DSTS, 0xC70C);
    assert_eq!(DALEPENA, 0xC720);
    assert_eq!(GEVNTADRLO, 0xC400);
    assert_eq!(GEVNTADRHI, 0xC404);
    assert_eq!(GEVNTSIZ, 0xC408);
    assert_eq!(GEVNTCOUNT, 0xC40C);
    assert_eq!(depcmdpar2(0), 0xC800);
    assert_eq!(depcmdpar1(0), 0xC804);
    assert_eq!(depcmdpar0(0), 0xC808);
    assert_eq!(depcmd(0), 0xC80C);
    assert_eq!(depcmd(3), 0xC83C);
    assert_eq!(GCTL_PRTCAP_DEVICE, 2 << 12);
    assert_eq!(DCTL_RUN_STOP, 1 << 31);
    assert_eq!(DCTL_CSFTRST, 1 << 30);
    assert_eq!(DCFG_SPEED_HS, 0);
    assert_eq!(DSTS_DEVCTRLHLT, 1 << 22);
    assert_eq!(CMD_SETEPCONFIG, 1);
    assert_eq!(CMD_SETTRANSFRESOURCE, 2);
    assert_eq!(CMD_SETSTALL, 4);
    assert_eq!(CMD_CLEARSTALL, 5);
    assert_eq!(CMD_STARTTRANSFER, 6);
    assert_eq!(CMD_ENDTRANSFER, 8);
    assert_eq!(CMD_DEPSTARTCFG, 9);
    assert_eq!(CMDACT, 1 << 10);
    assert_eq!(
        DEVTEN_DISCONNECT | DEVTEN_USBRST | DEVTEN_CONNECTDONE,
        0b111
    );
}

#[test]
fn dcfg_address_and_speed() {
    // DEVADDR is DCFG[9:3]; speed [2:0]; other bits kept.
    assert_eq!(
        dcfg_with_addr(0x0008_0000 | (0x7F << 3) | 4, 5),
        0x0008_0000 | (5 << 3) | 4
    );
    assert_eq!(dcfg_high_speed(0x0008_0004 | (9 << 3)), 0x0008_0000);
}

#[test]
fn dsts_speed_decode() {
    assert_eq!(link_speed(0x0000_0000), LinkSpeed::High);
    assert_eq!(link_speed(0x0002_0001), LinkSpeed::Full);
    // Older cores report full speed as 3 (FULLSPEED1, 48 MHz PHY clock).
    assert_eq!(link_speed(3), LinkSpeed::Full);
    assert_eq!(link_speed(4), LinkSpeed::Unsupported(4));
    assert_eq!(bulk_mps(LinkSpeed::High), 512);
    assert_eq!(bulk_mps(LinkSpeed::Full), 64);
}

#[test]
fn depcmd_fields() {
    assert_eq!(depcmd_param(2), 2 << 16);
    // CMDACT clear, status 1 (no resource), resource index 5.
    let r = (5 << 16) | (1 << 12) | CMD_STARTTRANSFER;
    assert_eq!(depcmd_status(r), 1);
    assert_eq!(depcmd_rsc_idx(r), 5);
}

#[test]
fn trb_bits() {
    let t = trb(0x1_2345_6780, 0x0123_4567, TrbKind::Setup, true, true);
    assert_eq!(t.bpl, 0x2345_6780);
    assert_eq!(t.bph, 0x1);
    // Size is the 24-bit BUFSIZ field.
    assert_eq!(t.size, 0x0023_4567);
    assert_eq!(t.ctrl, TRB_HWO | TRB_LST | TRB_IOC | (2 << 4));
    let t = trb(0x1000, 512, TrbKind::Normal, false, false);
    assert_eq!(t.ctrl, TRB_HWO | (1 << 4));
    assert_eq!(TRB_HWO, 1 << 0);
    assert_eq!(TRB_LST, 1 << 1);
    assert_eq!(TRB_ISP, 1 << 10);
    assert_eq!(TRB_IOC, 1 << 11);
    assert_eq!(TrbKind::Status2 as u32, 3);
    assert_eq!(TrbKind::Status3 as u32, 4);
    assert_eq!(TrbKind::Data as u32, 5);
    // Completed TRB: remaining bytes in BUFSIZ, TRBSTS in [31:28].
    assert_eq!(trb_remaining(0x1000_0100), 0x100);
    assert_eq!(trb_status(0x1000_0100), 1);
}

#[test]
fn decode_device_events() {
    assert_eq!(decode(0x0000_0001), Event::Disconnect);
    assert_eq!(decode(0x0000_0101), Event::Reset);
    assert_eq!(decode(0x0000_0201), Event::ConnectDone);
    assert_eq!(decode(0x0000_0301), Event::LinkChange);
    // A device event of another type, and a non-device (bit 0 set, type != 0)
    // event, are passed through raw.
    assert_eq!(decode(0x0000_0701), Event::Other(0x0000_0701));
    assert_eq!(decode(0x0000_0003), Event::Other(0x0000_0003));
}

#[test]
fn decode_ep_events() {
    assert_eq!(
        decode((1 << 6) | (3 << 1)),
        Event::Ep {
            phys: 3,
            kind: EpEvent::XferComplete,
            status: 0
        }
    );
    // XferNotReady on EP0 IN, status = control status phase (2).
    assert_eq!(
        decode((2 << 12) | (3 << 6) | (1 << 1)),
        Event::Ep {
            phys: 1,
            kind: EpEvent::XferNotReady,
            status: 2
        }
    );
    assert_eq!(
        decode((0xABCD << 16) | (7 << 6) | (5 << 1)),
        Event::Ep {
            phys: 5,
            kind: EpEvent::CmdComplete,
            status: 0
        }
    );
    assert_eq!(
        decode((2 << 6) | (2 << 1)),
        Event::Ep {
            phys: 2,
            kind: EpEvent::XferInProgress,
            status: 0
        }
    );
    // RxTxFifo (4) / Stream (6) are not used: raw.
    assert_eq!(decode(4 << 6), Event::Other(4 << 6));
}

#[test]
fn phys_numbering() {
    assert_eq!(phys(0, false), 0);
    assert_eq!(phys(0, true), 1);
    assert_eq!(phys(1, false), 2);
    assert_eq!(phys(1, true), 3);
    assert_eq!(phys(2, true), 5);
    assert_eq!(phys_of_addr(0x01), 2);
    assert_eq!(phys_of_addr(0x81), 3);
    assert_eq!(phys_of_addr(0x82), 5);
}

#[test]
fn ep_config_bulk_in_512() {
    // Linux dwc3_gadget_set_ep_config, ACTION_INIT, high speed, EP1 IN bulk
    // 512 (phys 3): param0 = EP_TYPE(2)<<1 | MPS(512)<<3 | FIFO_NUMBER(3>>1)<<17;
    // param1 = XFER_IN_PROGRESS_EN (non-control) | EP_NUMBER(3)<<25; param2 0.
    assert_eq!(
        ep_config_params(3, EpType::Bulk, 512, 0),
        [0x0002_1004, 0x0600_0200, 0]
    );
}

#[test]
fn ep_config_other_endpoints() {
    // EP1 OUT bulk 512: no FIFO number on OUT.
    assert_eq!(
        ep_config_params(2, EpType::Bulk, 512, 0),
        [0x0000_1004, (2 << 25) | DEPCFG_XFER_IN_PROGRESS_EN, 0]
    );
    // EP0 OUT/IN control 512 (Linux dwc3_gadget_ep0_desc): XferComplete +
    // XferNotReady, IN uses FIFO 0.
    let ctl = DEPCFG_XFER_COMPLETE_EN | DEPCFG_XFER_NOT_READY_EN;
    assert_eq!(
        ep_config_params(0, EpType::Control, 512, 0),
        [512 << 3, ctl, 0]
    );
    assert_eq!(
        ep_config_params(1, EpType::Control, 512, 0),
        [512 << 3, ctl | (1 << 25), 0]
    );
    // EP2 IN interrupt 64, bInterval 6 → bInterval_m1 5 at [23:16], FIFO 2.
    assert_eq!(
        ep_config_params(5, EpType::Interrupt, 64, 6),
        [
            (3 << 1) | (64 << 3) | (2 << 17),
            DEPCFG_XFER_IN_PROGRESS_EN | (5 << 16) | (5 << 25),
            0
        ]
    );
    // bInterval_m1 is capped at 13.
    assert_eq!(
        ep_config_params(5, EpType::Interrupt, 64, 16)[1] >> 16 & 0xFF,
        13
    );
    // ACTION_MODIFY for the ConnectDone EP0 re-config.
    assert_eq!(
        ep_config_modify(ep_config_params(0, EpType::Control, 64, 0))[0],
        (64 << 3) | DEPCFG_ACTION_MODIFY
    );
    assert_eq!(xfer_resource_params(), [1, 0, 0]);
}

#[test]
fn out_packets_split() {
    // 600 bytes on a 512 link: one full packet, one short tail.
    assert_eq!(out_packets(600, 16384, 512), vec![(0, 512), (512, 88)]);
    // Exact multiple ended by a short packet = a ZLP closed it.
    assert_eq!(
        out_packets(1024, 16384, 512),
        vec![(0, 512), (512, 512), (1024, 0)]
    );
    // The TRB filled completely: no ZLP implied, the transfer continues.
    let full = out_packets(16384, 16384, 512);
    assert_eq!(full.len(), 32);
    assert_eq!(full[31], (15872, 512));
    // A bare ZLP.
    assert_eq!(out_packets(0, 16384, 512), vec![(0, 0)]);
    // Full speed.
    assert_eq!(out_packets(70, 16384, 64), vec![(0, 64), (64, 6)]);
}

#[test]
fn in_transfer_totals() {
    let mut t = InTransfer::new();
    assert_eq!(t.chunk(65536, false), None);
    assert_eq!(t.chunk(65536, false), None);
    assert_eq!(t.chunk(512, true), Some(131_584));
    // The next transfer starts from zero.
    assert_eq!(t.chunk(12, true), Some(12));
    t.chunk(100, false);
    t.reset();
    assert_eq!(t.chunk(20, true), Some(20));
}

#[test]
fn event_ring_position() {
    assert_eq!(EVENT_BUF_BYTES, 4096);
    assert_eq!(next_lpos(0, 4), 4);
    assert_eq!(next_lpos(4092, 4), 0);
    assert_eq!(next_lpos(4088, 12), 4);
    assert_eq!(gevntcount_pending(0x8000_1008), 0x1008);
}

#[test]
fn ep0_two_stage() {
    let mut m = Ep0Machine::new();
    assert_eq!(m.armed(), Ep0Do::ArmSetup);
    assert_eq!(m.xfer_complete(0), Ep0Do::DecodeSetup);
    // SET_ADDRESS: no data; status IN waits for XferNotReady(Status).
    assert_eq!(m.setup(Ep0Plan::NoData), Ep0Do::Nothing);
    assert_eq!(
        m.not_ready(1, CTRL_PHASE_STATUS),
        Ep0Do::StartStatus {
            phys: 1,
            kind: TrbKind::Status2
        }
    );
    assert_eq!(m.xfer_complete(1), Ep0Do::ArmSetup);
    assert_eq!(m.xfer_complete(0), Ep0Do::DecodeSetup);
}

#[test]
fn ep0_status_notready_before_decision() {
    let mut m = Ep0Machine::new();
    m.armed();
    m.xfer_complete(0);
    // The XferNotReady(Status) was already latched (seen first).
    assert_eq!(m.not_ready(1, CTRL_PHASE_STATUS), Ep0Do::Nothing);
    assert_eq!(
        m.setup(Ep0Plan::NoData),
        Ep0Do::StartStatus {
            phys: 1,
            kind: TrbKind::Status2
        }
    );
}

#[test]
fn ep0_three_stage_in() {
    let mut m = Ep0Machine::new();
    m.armed();
    m.xfer_complete(0);
    assert_eq!(
        m.setup(Ep0Plan::In {
            len: 18,
            wlength: 64
        }),
        Ep0Do::StartData { phys: 1, len: 18 }
    );
    // A data-phase XferNotReady on the expected direction is benign.
    assert_eq!(m.not_ready(1, CTRL_PHASE_DATA), Ep0Do::Nothing);
    assert_eq!(m.xfer_complete(1), Ep0Do::Nothing);
    assert_eq!(
        m.not_ready(0, CTRL_PHASE_STATUS),
        Ep0Do::StartStatus {
            phys: 0,
            kind: TrbKind::Status3
        }
    );
    assert_eq!(m.xfer_complete(0), Ep0Do::ArmSetup);
}

#[test]
fn ep0_three_stage_in_zlp() {
    let mut m = Ep0Machine::new();
    m.armed();
    m.xfer_complete(0);
    // 64 bytes to a 255-byte wLength: a ZLP ends the data stage.
    assert_eq!(
        m.setup(Ep0Plan::In {
            len: 64,
            wlength: 255
        }),
        Ep0Do::StartData { phys: 1, len: 64 }
    );
    assert_eq!(m.xfer_complete(1), Ep0Do::StartData { phys: 1, len: 0 });
    assert_eq!(m.xfer_complete(1), Ep0Do::Nothing);
    assert_eq!(
        m.not_ready(0, CTRL_PHASE_STATUS),
        Ep0Do::StartStatus {
            phys: 0,
            kind: TrbKind::Status3
        }
    );
    // Exactly wLength: no ZLP.
    let mut m = Ep0Machine::new();
    m.armed();
    m.xfer_complete(0);
    m.setup(Ep0Plan::In {
        len: 64,
        wlength: 64,
    });
    assert_eq!(m.xfer_complete(1), Ep0Do::Nothing);
}

#[test]
fn ep0_three_stage_out() {
    let mut m = Ep0Machine::new();
    m.armed();
    m.xfer_complete(0);
    // MTP Cancel: 6 data bytes; OUT TRB length is a multiple of 64.
    assert_eq!(
        m.setup(Ep0Plan::Out { wlength: 6 }),
        Ep0Do::StartData { phys: 0, len: 64 }
    );
    assert_eq!(m.xfer_complete(0), Ep0Do::OutReceived);
    assert_eq!(m.out_done(), Ep0Do::Nothing);
    assert_eq!(
        m.not_ready(1, CTRL_PHASE_STATUS),
        Ep0Do::StartStatus {
            phys: 1,
            kind: TrbKind::Status3
        }
    );
    assert_eq!(m.xfer_complete(1), Ep0Do::ArmSetup);
}

#[test]
fn ep0_stall_and_wrong_direction() {
    let mut m = Ep0Machine::new();
    m.armed();
    m.xfer_complete(0);
    assert_eq!(m.setup(Ep0Plan::Stall), Ep0Do::StallRestart);
    assert_eq!(m.armed(), Ep0Do::ArmSetup);
    // The host asks for OUT data where we expected IN: stall and restart
    // (Linux dwc3_ep0_xfernotready, DEPEVT_STATUS_CONTROL_DATA).
    m.xfer_complete(0);
    m.setup(Ep0Plan::In { len: 4, wlength: 4 });
    assert_eq!(m.not_ready(0, CTRL_PHASE_DATA), Ep0Do::StallRestart);
    // A completion that does not belong to the current phase is ignored.
    let mut m = Ep0Machine::new();
    m.armed();
    assert_eq!(m.xfer_complete(1), Ep0Do::Nothing);
    // A USB reset puts EP0 back to waiting for a SETUP.
    assert!(m.waiting_setup());
    m.xfer_complete(0);
    m.setup(Ep0Plan::NoData);
    assert!(!m.waiting_setup());
    m.reset();
    assert!(m.waiting_setup());
    assert_eq!(m.armed(), Ep0Do::ArmSetup);
    assert_eq!(m.xfer_complete(0), Ep0Do::DecodeSetup);
}

// ── USB reset vs a live export session (2026-11-16 final-review Important 1)

#[test]
fn reset_ends_a_session_only_after_the_link_was_configured() {
    // Signed in before the PC was plugged in: the enumeration resets arrive
    // with the link unconfigured and must not end the session.
    assert!(!reset_ends_session(false, true));
    // A reset of a configured link (the PC re-enumerates) ends it.
    assert!(reset_ends_session(true, true));
    // No session: nothing to end.
    assert!(!reset_ends_session(true, false));
    assert!(!reset_ends_session(false, false));
}
