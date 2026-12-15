# xHCI Enumeration — U-Boot Bare-Metal Reference (for Phase 2)

Source-accurate porting guide extracted from **U-Boot master** (`u-boot/u-boot`) — the ideal reference because it is a polled, no-OS xHCI host stack. All steps cite the real file/function. Use this to implement Phase 2 (Tasks 6–9) against a known-good implementation rather than inventing.

Controller: RK3588 DWC3 @ `0xFC000000` (xHCI MMIO at base, DWC3 globals at base+`0xC100`). PHY already brought up (`usb2phy_rk3588`); a device shows CONNECTED at the root port.

## Cross-cutting facts
- **xHCI cannot read a descriptor before Address Device** (`desc_before_addr=false`, `xhci.c:1449`). Order = **slot → address → descriptors**.
- **xHCI Address Device REPLACES the wire SET_ADDRESS** (`xhci.c:1210`). SET_CONFIGURATION → `xhci_set_configuration` does Configure Endpoint, then the request also goes on the wire.
- **CTX_SIZE = HCC_64BYTE_CONTEXT(HCCPARAMS1 bit2) ? 64 : 32** (`xhci.h:1072`). Every slot/EP context + DCBAA stride depends on it.

## 1. Controller start (`xhci_reset` → `xhci_mem_init` → `xhci_start`)
Op base = `hccr + (CAPLENGTH = cr_capbase & 0xff)`. Op regs: `USBCMD=0x00, USBSTS=0x04, PAGESIZE=0x08, DNCTRL=0x14, CRCR=0x18(64), DCBAAP=0x30(64), CONFIG=0x38, PORTSC[n]=0x400+0x10*(n)`. Cap: `DBOFF=0x14, RTSOFF=0x18`.
1. **Reset** (`xhci.c:184`): if `USBSTS.HCH(bit0)`==0 → clear `USBCMD.RUN(bit0)`, wait HCH set (16ms). Set `USBCMD.HCRST(1<<1)`; wait HCRST self-clear (250ms); **wait `USBSTS.CNR(1<<11)`==0 (250ms) — no doorbell/op writes until CNR clear.**
2. `CONFIG.MaxSlotsEn = HCSPARAMS1 & 0xff` first.
3. **DCBAA**: 256×u64, 64B-aligned, zeroed; `writeq(DCBAAP, dcbaa)`.
4. **Command ring**: 64 TRBs, link TRB at [63] → seg base with `LINK_TOGGLE(1<<1)`; `CRCR = (cmd_ring & ~0x3f) | RCS(cycle=1)`.
5. **Event ring**: 64 TRBs, **NO link TRB**.
6. **ERST**: 1 entry `{seg_addr, seg_size=64, 0}`; `ERDP = event_ring & ~0xf`; `ERSTSZ = (old & 0xffff0000) | 1`; `ERSTBA = erst`.
7. **Scratchpad** (`xhci.c:363`): `num_sp = HCS_MAX_SCRATCHPAD(HCSPARAMS2) = ((p>>16)&0x3e0)|((p>>27)&0x1f)`. If >0: alloc `u64 sp_array[num_sp]` + page-aligned buffers (page from PAGESIZE first-set-bit → `1<<(i+12)`); **`dcbaa[0] = sp_array`** (slot 0 = scratchpad, never a device). MANDATORY if num_sp>0 or controller faults at RUN.
8. Zero `DNCTRL`.
9. **`USBCMD.RUN=1`**; wait `USBSTS.HCH`==0 (16ms). Zero interrupter `irq_control`/`irq_pending` at `RTSOFF&~0x1f` + 0x20.

Ring/cycle (`xhci-ring.c:109` inc_enq): producer writes with `cycle_state`; link TRB at wrap XORs cycle into link control, flips `cycle_state` on last seg. Event consumer (`:435`): owned by SW iff `(event.flags & TRB_CYCLE)==cycle_state`; `inc_deq` toggles at end.

## 2. Port reset + speed (`xhci.c:902,1015`)
PORTSC bits: CONNECT=b0, PE=b1, OC=b3, **RESET=b4**, PLS=b8:5, POWER=b9, **SPEED=b13:10**, CSC=b17, PEC=b18, OCC=b20, PRC=b21, PLC=b22.
- **RW1C mask before every write**: `neutral = state & (XHCI_PORT_RO | XHCI_PORT_RWS)` (`xhci_port_state_to_neutral`) — else you clear CSC/PRC.
- Reset: `writel(neutral | PORT_RESET)`; poll RESET clear; ack PRC by writing 1 to bit21.
- Speed = `(PORTSC & (0xf<<10))`: `XDEV_FS=1<<10, XDEV_LS=2<<10, XDEV_HS=3<<10, XDEV_SS=4<<10` (= 1/2/3/4 in the field — matches our decode).

## 3. Enable Slot → Address Device
**Enable Slot** (`xhci.c:746`): `xhci_queue_command(0,0,0, TRB_ENABLE_SLOT=9)`; wait `TRB_COMPLETION=33`; `slot_id = (event.flags>>24)&0xff`; ack. Alloc out(device)+in(input) ctx + EP0 ring; **`dcbaa[slot_id] = out_ctx`**.

**Input context** (`xhci-mem.c:743`):
- Slot ctx: `dev_info = LAST_CTX(1)=1<<27 | route(0 for root device)`; `dev_info |= SLOT_SPEED = (PSI)<<10` at [23:20]; `dev_info2 = (root_port & 0xff)<<16` (1-based root port).
- EP0 ctx: `ep_info2 = EP_TYPE(CTRL_EP=4)=4<<3 | MAX_PACKET(mps)<<16 | ERROR_COUNT(3)=(3<<1)`. MPS by speed: SS=512, HS/FS=64, **LS=8**. `deq = ep0_ring | DCS(cycle=1)`; `tx_info = EP_AVG_TRB_LENGTH(8)`.
- Input Control ctx: `add_flags = SLOT_FLAG(1<<0) | EP0_FLAG(1<<1)`; `drop_flags=0`.

**Address Device** (`xhci.c:660`): `xhci_queue_command(in_ctx, slot_id, 0, TRB_ADDR_DEV=11)` — **single command, BSR=0** (no two-step). Wait completion; check COMP_SUCCESS=1; ack. Address readable from `out slot_ctx.dev_state & 0xff`.

Command TRB (`xhci-ring.c:294`): `f[0..1]=addr; f[2]=0; f[3]=TRB_TYPE(cmd) | (slot&0xff)<<24 | cycle`. Ring doorbell 0 (`DB_VALUE_HOST=0`).

## 4. Control transfers (`xhci-ring.c:844`)
EP0 DCI=1. Setup+[Data]+Status.
- **Setup TRB**: `f[0]=requesttype|request<<8|wValue<<16; f[1]=wIndex|wLength<<16; f[2]=TRB_LEN(8)|INTR_TARGET(0); f[3]=TRB_IDT(1<<6)|TRB_TYPE(SETUP=2)|TRT|cycle`. TRT (xHCI≥1.0, length>0): IN→`3<<16`, OUT→`2<<16`.
- **Data TRB** (length>0): `f[0..1]=buf; f[2]=TRB_LEN(len)|TD_SIZE|INTR_TARGET; f[3]=TRB_TYPE(DATA=3)|(IN?TRB_DIR_IN(1<<16):0)|(IN?TRB_ISP(1<<2):0)|cycle`.
- **Status TRB**: `f[3]=TRB_TYPE(STATUS=4)|TRB_IOC(1<<5)|((len>0&&IN)?0:TRB_DIR_IN)|cycle`.
- **Doorbell**: build TD with first-TRB cycle *deferred* (write real cycle last, `giveback_first_trb`); `writel(DB[slot_id], DB_VALUE(ep,0)=((ep+1)&0xff))` → EP0 = 1. Poll `TRB_TRANSFER=32`; ack via `ERDP = deq | ERST_EHB(1<<3)`.

## 5. Enumeration order (`common/usb.c`)
1. Enable Slot. 2. guess EP0 MPS (LS→8 else 64), no read yet. 3. Port reset. 4. Address Device (intercepts SET_ADDRESS). 5. `mdelay(10)`. 6. GET_DESCRIPTOR(device,8) to learn `bMaxPacketSize0`; if FS & differs → **Evaluate Context** (`TRB_EVAL_CONTEXT=13`, add_flags=EP0 only). 7. GET_DESCRIPTOR(device,18). 8. GET_DESCRIPTOR(config,9)→wTotalLength→GET_DESCRIPTOR(config,wTotalLength). 9. SET_CONFIGURATION.

Requests `{bRequest, bmRequestType, wValue, wIndex, wLength}`:
- GET_DESCRIPTOR device: `{6, 0x80, 0x0100, 0, 8 then 18}`
- GET_DESCRIPTOR config: `{6, 0x80, 0x0200, 0, 9 then wTotalLength}`
- SET_CONFIGURATION: `{9, 0x00, bConfigurationValue, 0, 0}`
- SET_ADDRESS: `{5, 0x00, devnum, 0, 0}` (xHCI intercepts → Address Device)

## 6. HID boot keyboard/mouse (`usb_kbd.c:481`)
After SET_CONFIGURATION (which ran Configure Endpoint):
1. Match iface: class==3, subclass==1 (boot), protocol==1(kbd)/2(mouse).
2. Find interrupt-IN EP: `(bmAttributes&3)==3 && (bEndpointAddress&0x80)`. `intpktsize=min(maxpacket,8)`, interval=bInterval.
3. **SET_PROTOCOL(boot=0)**: `{0x0B, 0x21, 0, bInterfaceNumber, 0}`.
4. **SET_IDLE**: `{0x0A, 0x21, (duration<<8)|0, ifnum, 0}` (duration 0 for interrupt).
5. **Configure Endpoint** adds interrupt-IN EP ctx (`xhci.c:485,593`): `ep_type=(bmAttr&3)|(dir<<2)` → Interrupt-IN = `3|(1<<2)=7`; `EP_INTERVAL` (LS/FS: `bInterval*8`→exp clamp[3,10]; HS/SS: `2^(bInterval-1)`); `MAX_PACKET(wMaxPacketSize)|ERROR_COUNT(3)`; fresh transfer ring, `deq=ring|DCS`. DCI for intr-IN = `epnum*2-1 +1`. add_flags = SLOT|EP_DCI. `xhci_queue_command(in_ctx, slot, 0, TRB_CONFIG_EP=12)`.
6. Poll: Normal TRB (`TRB_TYPE(NORMAL=1)|TRB_ISP|IOC`) on the EP ring, doorbell `DB_VALUE(ep,0)`, poll `TRB_TRANSFER` → 8-byte boot report → decode (usb_hid.rs) → inject into virtio_input.

## 7. DWC3 host init (`xhci-dwc3.c`/`dwc3/core.c`) — RK3588 has NO special glue
DWC3 globals at base+`0xC100`. Verify `GSNPSID & 0xffff0000 ∈ {0x55330000,0x33310000}`.
1. **Core soft reset**: `GCTL |= CORESOFTRESET(1<<11)`; PHY soft reset: `GUSB3PIPECTL[0] |= 1<<31`, `GUSB2PHYCFG |= 1<<31`, delay 100ms, clear both, delay 100ms; `GCTL &= ~CORESOFTRESET`.
2. `GCTL &= ~(SCALEDOWN|DISSCRAMBLE)`; clear `DSBLCLKGTNG` if pwropt=clk.
3. **USB2 PHY cfg quirks**: clear `GUSB2PHYCFG.SUSPHY(1<<6)` (dis_u2_susphy), clear `ENBLSLPM` (dis_enblslpm), clear `U2_FREECLK_EXISTS`. (utmi_wide → set PHYIF(1<<3) + 16-bit TRDTIM.)
4. **`GCTL[13:12] = PRTCAPDIR(HOST=1)`**.
RK3588: no OTG-reset dance (that's RK3399). Only DT quirk bits above.

## 9 Porting GOTCHAS (each cost a flash-round if missed)
1. **CNR gate** — wait `USBSTS.CNR==0` after HCRST before any doorbell/op write. QEMU clears instantly; real silicon doesn't.
2. **CTX_SIZE from HCCPARAMS1 bit2** — 64 vs 32-byte contexts; wrong stride = silent corruption.
3. **Scratchpad mandatory** if HCS_MAX_SCRATCHPAD>0 — `dcbaa[0]=sp_array` or fault at RUN.
4. **DCS bit** — TR Dequeue Ptr bit0 must = ring initial cycle (1).
5. **First-TRB cycle deferral** — build TD with inverted cycle on first TRB, flip last.
6. **RW1C PORTSC** — mask change bits (state_to_neutral) before writes.
7. **Address Device replaces wire SET_ADDRESS** — don't send both.
8. **FS maxpacket = Evaluate Context** (TRB_EVAL_CONTEXT=13), gated on speed==FULL.
9. **No RK3588 special glue** — only the GUSB2PHYCFG/GUSB3PIPECTL quirk bits; no RK register pokes.

## Constants (include/usb/xhci.h, include/linux/usb/dwc3.h)
TRB types: NORMAL=1,SETUP=2,DATA=3,STATUS=4,LINK=6,ENABLE_SLOT=9,ADDR_DEV=11,CONFIG_EP=12,EVAL_CONTEXT=13,TRANSFER=32,COMPLETION=33,PORT_STATUS=34.
TRB ctrl: CYCLE=1<<0,ISP=1<<2,CHAIN=1<<4,IOC=1<<5,IDT=1<<6,DIR_IN=1<<16; TYPE(t)=t<<10; TX_TYPE(p)=p<<16 (DATA_OUT=2,DATA_IN=3); LEN(p)=p&0x1ffff; INTR_TARGET(p)=(p&0x3ff)<<22.
Slot/EP: SLOT_ID_FOR_TRB(s)=(s&0xff)<<24; TO_SLOT_ID(f)=(f>>24)&0xff; EP_ID_FOR_TRB(e)=((e+1)&0x1f)<<16; EP_TYPE(t)=t<<3 (CTRL=4,BULK_IN=6,INT_IN=7); MAX_PACKET(p)=(p&0xffff)<<16; MAX_BURST(p)=(p&0xff)<<8; ERROR_COUNT(p)=(p&3)<<1; EP_INTERVAL(p)=(p&0xff)<<16; EP_AVG_TRB_LENGTH(p)=p&0xffff; LAST_CTX(p)=p<<27.
Input ctrl: SLOT_FLAG=1<<0, EP0_FLAG=1<<1. Doorbell: DB_VALUE_HOST=0, DB_VALUE(ep,s)=((ep+1)&0xff)|(s<<16).
Regs: CMD_RUN=1<<0,CMD_RESET=1<<1; STS_HALT=1<<0,STS_CNR=1<<11; ERST_EHB=1<<3,ERST_SIZE_MASK=0xffff<<16,ERST_PTR_MASK=0xf; CMD_RING_RSVD=0x3f.
DWC3: REG_OFFSET=0xC100; GCTL_PRTCAPDIR(n)=n<<12 (HOST=1,DEV=2,OTG=3); GCTL_CORESOFTRESET=1<<11; GUSB2PHYCFG_SUSPHY=1<<6,_PHYIF=1<<3,_PHYSOFTRST=1<<31; GUSB3PIPECTL_PHYSOFTRST=1<<31.
Timeouts: HALT=16ms, RESET=250ms, XHCI=5000ms.
