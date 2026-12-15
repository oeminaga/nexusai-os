# How Commercial ICU Multiparameter Monitors Partition Hardware and Software

Research date: 2026-11-17. Scope: Philips IntelliVue, GE CARESCAPE, Mindray BeneVision, Dräger Infinity, Nihon Kohden, Masimo Root/Radical-7, Spacelabs. Primary sources were preferred: service manuals, vendor security advisories, the NIST CMVP, and FDA/regulator recall records. Anything not directly sourced is marked as inferred or listed under Gaps.

The strongest primary source found is the **GE CARESCAPE Monitor B650 Technical Manual, SW v1, 4th ed., 28 June 2012 (doc M1165897A)**. Its full text was extracted and quoted below ([PDF, usme.com mirror](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)). It is the best available reference architecture.

## Q1. Processors and operating systems: host versus measurement modules

### Takeaway
Two RTOS families appear on bedside hosts. GE CARESCAPE and Masimo Root/Radical-7 run hardened, custom embedded Linux. Spacelabs Xprezzon/Qube run VxWorks 6.6. Philips MX-series has a separate "realtime system" for monitoring and an optional Windows PC (iPC) beside it. Mindray and Spacelabs keep Windows on central stations, viewers and servers, not on the bedside unit. The GE manual shows that even inside one "host" board there is more than one processor and more than one OS image: a main CPU and a separate module-bus microcontroller, each running Linux, each under its own watchdog.

### Cited Findings

**GE CARESCAPE B650 (B450/B850 are the same family, Bx50)**
- The manual says the monitor is "Based on the Linux Operating System". It has a built-in firewall limiting external communication to a few ports on the IX Network ([GE B650 Technical Manual 2012, §security](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- Hardening and integrity are documented in the same manual:
  - The monitor "performs integrity checking on the root file system". Any change "will generate an error to the patient monitoring software application", which then "display[s] a technical alarm".
  - Access to core OS functions was restricted or removed.
  - There is no antivirus, deliberately ("To provide seamless real-time patient monitoring").
  - Patches must pass GE V&V before they can be applied.

  Source: [GE B650 Technical Manual](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf).
- Main processor: "non-volatile flash memory for the bootloader software and Linux kernel and volatile SDRAM". A detachable USB Disk-On-Module (uDOM) holds application and service software and settings. The uDOM "may hold two versions of the software in different partitions: inactive and active", which is an A/B layout ([GE B650 Technical Manual p.97](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- **Ethernet Module Bus Controller (EMBC):** "has its own micro controller", with its own bootloader in serial flash, "NAND flash for EMBC application software and Linux kernel", and its own SDRAM. It talks to the main processor over Ethernet. It provides the recorder serial link, the **RS-485 module bus for E-modules and the PSM**, and the analog ECG/IBP outputs plus marker-out for defibrillator/IABP sync ([GE B650 Technical Manual p.97](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- A third processor, the **PMC CPU** (Power Management Controller) on the DC/DC board, controls the supplies and battery. It talks to the CPU board over serial and to boards over I2C. It enables the per-port module power circuit breakers, for example VSYS to the PDM only after "a PDM ID resistor has been detected" ([GE B650 Technical Manual pp.96, 102](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- "Watchdog timers control the operation of the main processor and EMBC processor software execution." The board also has I2C ADC and SPI temperature monitoring of CPU supply rails and board temperature ([GE B650 Technical Manual p.97](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- The display controller is integrated into the CPU board (LVDS to the panel, DVI-I for a clone display). "The CPU board ... takes care of the user input and acquisition data processing and displays the processed information" ([GE B650 Technical Manual §2.2.1](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- A GE CARESCAPE platform brochure (2019) also describes a "proprietary, hardened Linux operating system", per search-result snippet. The fetch failed with HTTP 502, so this is unverified ([GE CARESCAPE V3 brochure](https://gehealthcare.co.uk/-/jssmedia/global/products/images/accessories--supplies/carescape-v3-platform-brochurejb02558xx1may19.pdf?rev=-1)).
- GE's security page lists VxWorks URGENT/11 CVEs (CVE-2019-12255..12265) as under assessment. I did not confirm which GE monitor products use VxWorks ([GE Healthcare security](https://www.gehealthcare.com/en-in/security)).

**Masimo Root / Radical-7**
- The NIST CMVP certificate #4788, "Masimo Cryptographic Module", validated 2024-09-04, lists two tested environments ([NIST CMVP #4788](https://csrc.nist.gov/projects/cryptographic-module-validation-program/certificate/4788)):
  - "Custom Linux OS, Linux kernel 2.6.38, on Masimo Radical-7 with ARM Cortex-A8 (ARMv7-A)"
  - "Custom Linux OS, Linux kernel 4.9.43, on Masimo Root with ARM Cortex-A8 (ARMv7-A)"
- Root takes plug-in MOC-9 measurement modules (third-party and Masimo parameters) ([Masimo MOC-9](https://engineering.masimo.com/products/root/moc9/)). I found no processor or OS data for the MOC-9 modules.

**Spacelabs**
- The Spacelabs URGENT/11 advisory (updated 2020-02-04) lists Xprezzon 91393 (v3.00.00–3.08.02), Qube 91390, Qube Mini 91389 and the UVSL monitors 91367/91369/91370/91387 as "VxWorks 6.6". It adds that "Older Ultraview Spacelabs central monitors ... used VxWorks 6.6" ([Spacelabs URGENT/11 advisory](https://spacelabshealthcare.com/products/security/security-advisories-and-archives/urgent-11-vulnerability-in-vxworks-ipnet-service/)).
- Spacelabs products on Windows Embedded are the Xhibit central, the XC4, and the Xhibit Telemetry Receiver (XTR 96280: Windows Embedded Standard 7 SP1). Bedside units are listed separately under VxWorks 6.6 ([Spacelabs BadAlloc bulletin 079-0242-00 RevB](https://manuals.spacelabshealthcare.com/wp-content/uploads/2021/05/079-0242-00RevB-Customer-Bulletin-BadAlloc-Cybersecurity-Vulnerability-1.pdf); [Spacelabs PrintNightmare bulletin](https://manuals.spacelabshealthcare.com/wp-content/uploads/2021/07/079-0243-00RevB-Security-Bulletin-PrintNightmare-Cybersecurity-Vulnerability-Final.pdf)). These were read as search-result excerpts, not opened in full.

**Philips IntelliVue MX600/700/800 (and MX850)**
- The MX800 user manual describes the optional integrated PC (iPC) as "a fan-less, medical-grade PC that uses MS Windows 7 (or XP)". The iPC "can share the display with the MX800's realtime system". This implies the monitoring software runs on a separate, non-Windows "realtime" subsystem ([Philips MX800 user manual](https://cdn.shopify.com/s/files/1/0579/5374/7139/files/Philips_IntelliVue_MX800_user_manual.pdf)). Read as a search excerpt.
- Philips markets the MX850 iPC as running "a standard Windows® operating system" ([Philips MX850](https://acc.philips.hu/healthcare/product/HC866470/intellivue-mx850-bedside-patient-monitor)). The IntelliVue XDS (Windows applications) can run on the MX600/700/800 iPC or on a separate PC ([IntelliVue XDS manual](https://medaval.ie/docs/manuals/Intellivue-XDS-Manual.pdf)).
- I did not find which OS the IntelliVue realtime monitoring side runs. The CISA advisories ICSMA-18-156-01, ICSMA-19-255-01 and ICSMA-20-233-01 cover the MX800 but, per the search results, do not name its OS ([CISA ICSMA-18-156-01](https://cisa.gov/ics/advisories/ICSMA-18-156-01); [CISA ICSMA-19-255-01](https://www.cisa.gov/news-events/ics-medical-advisories/icsma-19-255-01)).

**Mindray**
- Mindray's monthly "Security Patches for Mindray Products Running on Windows OS" (Dec 2025, released 2026-01-04) lists only these products: BeneVision CMS, CMS Viewer, BeneVision Mobile Server, Hypervisor X CMS, eGateway and iView. They run Windows 10 1809/1607 and Server 2016/2019. No bedside BeneVision N-series, ePM or iPM monitor is listed ([Mindray Windows patch notice Dec 2025](https://www.mindray.com/content/dam/xpace/en/resources/support-doc/security-patches/mindray-products-running-on-windows-os-dec-2025.pdf); full text extracted).
- The BeneVision N-series 510(k) summary distinguishes storage by model: SSD on the N22 and N19, eMMC on the N17, N15, N12 and N1 ([FDA K182075](https://www.accessdata.fda.gov/cdrh_docs/pdf18/K182075.pdf), via search snippet).

**Dräger Infinity, Nihon Kohden**
- I found no primary source naming the OS of the Infinity M540, Delta, or Nihon Kohden Life Scope bedside monitors. Dräger's server-side Access and Control Package runs on "standard Windows operating systems" ([Dräger ACP PI](https://www.draeger.com/Content/Documents/Products/Access-and-Control-Package-pi-101014-en-MASTER.pdf)). Dräger published a VxWorks URGENT/11 advisory ([static.draeger.com/security](https://static.draeger.com/security), referenced by CISA), but I did not retrieve its product list. RAPS reports that Dräger named the Babyleo TN500 warmer as affected ([RAPS](https://www.raps.org/resource/operating-system-vulnerabilities-in-many-medical-d.html)).
- Nihon Kohden: CVE-2025-59668 is a NULL-pointer DoS in the CNS-6201 central monitor; the OS is not stated ([OffSeq summary](https://radar.offseq.com/threat/cve-2025-59668-null-pointer-dereference-in-nihon-k-416d4a22), secondary).

**QNX**
- QNX claims that "the world's largest medical device manufacturers" use it for patient monitoring, without naming them ([BlackBerry blog 2016](https://blogs.blackberry.com/en/2016/01/qnx-prescribed-for-more-than-just-cars)). It has shown a reference multi-parameter monitor on NXP i.MX6 ([Embedded Computing, FTF 2016](https://embeddedcomputing.com/application/healthcare/personal-medical-devices/nxp-ftf-2016-multi-parameter-patient-monitoring-with-qnx-and-nxps-i-mx6)). I found no source tying QNX to any of the named monitor brands.

### Inferences
- The industry pattern is a hardened embedded OS on the bedside unit, either Linux (GE, Masimo) or VxWorks (Spacelabs), with Windows pushed out to central stations, servers and optional side PCs. Philips keeps its Windows iPC as a physically separate PC beside the "realtime system". **Inferred** from the sources above; Philips' realtime OS is unconfirmed.
- GE's design splits functions across processors even inside the host: the main CPU, a module-bus coprocessor (EMBC), and a power-management MCU (PMC). A single-SoC RK3588 design would need to reproduce that split logically, for example dedicated cores, a separate MCU, or both. Inferred.
- GE uses A/B software partitions, root-filesystem integrity checks that raise a technical alarm, and no AV, for real-time reasons. All of this maps directly onto NexusAI's existing OTA A/B and audit design. Inferred.

### Gaps
- No teardown-level processor part numbers were found: the GE main CPU or EMBC MCU, the Philips MMS (X2/X3) CPU, or any Mindray processor.
- Not found: the OS of the Philips IntelliVue realtime system, Dräger M540/Delta, Nihon Kohden Life Scope, and Mindray N-series/ePM bedside units. No open-source/GPL notices were found for any vendor.

## Q2. Is the measurement-server and host split universal? Where are alarms computed, and what happens when the host or display fails?

### Takeaway
Every major vendor uses detachable multiparameter acquisition modules: GE PDM/PSM/E-modules, Philips MMS/X2/X3, Masimo MOC-9, and the Dräger M540 pod-style monitor. Philips X2/X3 and GE PDM-plus-Transport-Pro can act as standalone transport monitors with their own alarms. The GE manual shows alarm annunciation hardware with redundancy: a main speaker with audio feedback, a backup buzzer on a separate board for speaker failure and sudden power loss, and alarm-light LEDs driven by a separate board. In companion/docked mode, Philips module alarms are presented by the host. Exactly where alarm detection runs (module or host) is not stated in the sources I found.

### Cited Findings
- GE PDM/PSM: the B650 has "standard docking for the following multiparameter hemodynamic modules: Patient Data Module (PDM) and Patient Side Module (PSM)". Optional E-modules add gases, brain monitoring and NMT ([GE B650 Technical Manual §2.2.1](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- GE PDM as continuity device: it "powers the Transport Pro device in case of a depleted or missing battery to ensure monitoring continuity" ([GE PDM spec sheet](https://usme.com/wp-content/uploads/2022/06/GE-pdm-spec-sheet.pdf), search snippet).
- GE audio and alarm annunciation chain ([GE B650 Technical Manual pp.97–99, 141](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)):
  - "The CPU board has a tone generator and audio amplifier that sends the audible alarm signals to the main speaker. Audio feedback controls the operation of the speaker."
  - The user-interface board "provides a back-up speaker function using a buzzer in case of a main speaker failure" and "provides a visual and audible power failure alarm control in case of sudden system power loss".
  - "Buzzer ... functions as a back-up speaker and also provides an audible power loss alarm."
  - Alarm-light board: red/yellow/blue LEDs, switched by the UI board "according to the information received from the CPU board".
  - Technical message "Speaker failure", cause "CPU tone generator or audio amplifier failure", with the note "Speaker failure is tested only during start-up."
  - Cold start: alarm lights flash and the speaker beeps, as a power-on self-test.
- GE logs: a PDM log, and a System log of "OS events and errors ... clinical application startup and recovery information, power on self-test results". The manual describes "clinical application startup and recovery", which implies the application is supervised and restarted on failure ([GE B650 Technical Manual](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- GE alarm data survives a power cycle: the B850 user manual has a section on "stored alarm data during a power cycle or power loss" ([GE CARESCAPE modular monitors user's manual](https://www.bioclinicalservices.com.au/ge/carescape-b850/carescape-modular-monitors-users-manual-sw-ver-2-dec-2012), search snippet only).
- Philips X3: once detached, "the X3 turns into a compact, highly robust transport monitor, delivering patient vital signs, waveforms, and alarms" ([Philips IntelliVue X3](https://www.philips.com.au/healthcare/product/HC867030)).
- Philips companion mode: an older IntelliVue TRx entry says that in companion mode, when the host lacks connectivity, the module gives no alarms and shows only local numerics. For the X2, the host shows a "Companion Mode" bar and "No Alarm Display". On reattaching to the same monitor, alarm limits are restored; on a different monitor, only the label is kept. These come from search-result summaries of [Philips TRx manual INOPs](https://manualslib.com/manual/1310625/Philips-Intellivue-Trx.html?page=86) and [IntelliVue manual](https://medaval.ie/docs/manuals/Intellivue-Manual.pdf). **Partially verified.** The X3 IFU fetch returned HTTP 403.
- Philips 2012 recall Z-1134-2012: alarms announced at the bedside were not announced at the central station. Philips stated "the primary alarm function at the bedside monitor is not affected". This establishes that the bedside is the primary alarm system and the central station is secondary ([FDA recall 107347](https://www.accessdata.fda.gov/scripts/cdrh/cfdocs/cfres/res.cfm?id=107347)).

### Inferences
- The split between acquisition module and host is near-universal in high-acuity monitors. Its purpose is transport continuity: the patient stays wired to the module while the host changes. Inferred from GE, Philips and Masimo.
- GE's alarm-output design suggests that a failure of the primary alarm path (speaker or main power) is meant to be annunciated by hardware partly independent of the main CPU (a buzzer on the UI board). However, the light board takes commands from the CPU, so a hung main CPU is covered by the watchdog, not by an independent alarm engine. **Inferred.** The manual does not describe behavior during a CPU hang beyond watchdog control.
- A direct requirement for the RK3588 design follows: a hardware-independent "alarm system failure" annunciator, such as a buzzer driven by a supervisor MCU or PMIC watchdog, plus a speaker self-test with audio feedback. Inferred.

### Gaps
- Not found: an explicit vendor statement on whether physiological alarm detection runs on the module (PDM/MMS) or the host, or on display-freeze behavior (whether a frozen display with running audio is detected). IEC 60601-2-49 and 60601-1-8 requirements were not researched here.

## Q3. Module-to-host communication and integrity

### Takeaway
GE uses two buses: Ethernet ("ePort") for the PDM, and RS-485 for E-modules and the PSM, both terminated on a dedicated EMBC coprocessor. Module power is gated per port by the power MCU after the module is identified. I found no published frame-level integrity detail (CRC, sequence numbers).

### Cited Findings
- "The main processor provides one link layer interface for the external RJ-45 Ethernet ports and ePort DB9 PDM interface ... The CPU board provides a physical layer Ethernet interface for the 10-pin ePort connector in the PDM docking station." The module frame flex "routes the Ethernet communication lines to a PDM module" and "routes the RS-485 communication lines to a PSM module"; the E-module interface board "routes the RS-485 communication lines ... to the E-modules" and generates +5VMod ([GE B650 Technical Manual pp.98, 102–103](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- Per-port power gating: "VSYS PDM circuit breaker is enabled by a control signal set by the PMC CPU after a PDM ID resistor has been detected", and only "providing that the other PDM connection port is not connected". The second condition is an interlock against two PDM connections at once ([GE B650 Technical Manual p.102](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- GE network segregation: the MC Network carries real-time patient data to the CIC Pro central station; the IX Network carries enterprise traffic (MUSE, printers, Webmin, InSite remote service) and is wired-only and firewalled. "The wireless MC Network shall be logically separated to its own virtual LAN with a dedicated SSID"; S/5 wireless needs "dedicated access points that are physically isolated" ([GE B650 Technical Manual §2.2.5, network security](https://usme.com/wp-content/uploads/2022/06/GEHC-Service-Manual_CARESCAPE-Monitor-B650-v1.pdf)).
- The 2018 CARESCAPE recall shows the risk of that coupling. Under a prolonged network overload, multiple Bx50 monitors "may simultaneously restart as designed. The monitor restart will not be completed until the network issue has been corrected" ([Medsafe NZ recall](https://medsafe.govt.nz/hot/Recalls/RecallDetail.asp?ID=23614)). A B850 may instead lose its connection to the PDM and display "PDM module removed" ([Health Canada 2018-09-12](https://recalls-rappels.canada.ca/en/alert-recall/carescape-monitors-b450-b650-and-b850-2018-09-12)). Swissmedic: if the network is configured correctly, "a network overload situation should not occur" ([Swissmedic FSCA](https://fsca.swissmedic.ch/mep/api/publications/Vk_20181213_08/documents/3)).

### Inferences
- In the Bx50 design, a network fault upstream could restart the host and even break the host-to-PDM link. That suggests the patient-network stack and the acquisition link were not isolated well enough in that software generation. Lesson for NexusAI: the acquisition path and alarm engine must not depend on, or be starved by, the hospital network stack. Rate-limit and isolate the NIC on its own core or partition. Inferred.

### Gaps
- Not found: the PDM-to-host protocol (GE Ethernet framing, Philips MMS link), CRC or sequence schemes, and Philips, Mindray or Dräger module bus types. No CAN usage was found for any vendor.

## Q4. Recalls and field notices: software freezes, hangs, missed alarms

### Takeaway
Recurring failure classes are:
- the alarm not propagating to the central station (a software change-control failure),
- network overload causing host restarts or loss of the module link,
- reboot loops,
- freezes at startup or during heavy features (12-lead),
- loss of monitoring after a hardware service action (the timekeeper),
- alarm-off usability errors.

### Cited Findings
- **Philips IntelliVue MP20–MP90, MX600/700/800, rev H (≤ H.15.36). Z-1134-2012, Class 2, 83,534 units.** "Central station monitors may not alarm (either visual or audible) when an alarm is announced at the affected patient monitor." Root cause: "Software change control." Terminated 2017-02-15 ([FDA recall 107347](https://www.accessdata.fda.gov/scripts/cdrh/cfdocs/cfres/res.cfm?id=107347)).
- **GE CARESCAPE B450/B650/B850 (2018).** Simultaneous restarts and loss of PDM connection under network overload ([Health Canada](https://recalls-rappels.canada.ca/en/alert-recall/carescape-monitors-b450-b650-and-b850-2018-09-12); [Medsafe](https://medsafe.govt.nz/hot/Recalls/RecallDetail.asp?ID=23614)). The FDA record is likely Z-0095/0096-2019 ([aggregator](https://api.ai-analytics.org/recall/Z-0095-2019), unverified secondary).
- **GE B650 (2012).** "The device may enter into a constant reboot loop causing the monitor to reboot continuously", fixed by software upgrade ([Medsafe](https://medsafe.govt.nz/hot/Recalls/RecallDetail.asp?ID=13321), search snippet).
- **GE CARESCAPE Canvas 1000 / Canvas Smart Display / certain B850 and B650. Z-2172-2024.** Potential loss of monitoring, linked to the CPU timekeeper replacement ([aggregator Z-2172-2024](https://api.ai-analytics.org/recall/Z-2172-2024), secondary; the FDA primary record was not opened).
- **Philips Tempus Pro. Z-1729-2025.** Monitors freeze at startup and freeze or reboot during 12-lead ECG; fixed by software FCO86700012 ([FDA recall 213456](https://www.accessdata.fda.gov/scripts/cdrh/cfdocs/cfres/res.cfm?id=213456), search summary).
- **Philips IntelliVue MX400 / MP5. Z-0862-2026.** Could fail to alarm, attributed to user error. Fix: a confirmation step when turning alarms off ([FDA recall 217176](https://www.accessdata.fda.gov/scripts/cdrh/cfdocs/cfRES/res.cfm?id=217176), search summary).
- **Philips IntelliVue MX40. Z-1746-2014.** Alarms might not resume after the pause timer ended (search summary of the FDA database; record id not captured).
- **GE Portrait Core Services. Z-3036-2026 (Aug 2026).** A software issue could cause loss of monitoring at the hub and central viewer, and alarm settings could be reset to factory defaults after an update ([SoftwareCPR](https://www.softwarecpr.com/2026/08/fda-recall-software-issue-may-result-in-a-loss-of-patient-monitoring/)).
- **Datascope/Mindray Panorama (2009).** A central-station freeze tied to alarm audio playback (search summary; record not opened).

### Inferences (architectural lessons)
1. **The bedside is the primary alarm system.** Remote and central propagation is secondary, but its failure must itself be detected and annunciated (Philips 2012).
2. **Network load must never restart or starve acquisition or alarms** (GE 2018). Partition the network stack and give it bounded CPU and memory.
3. **Reboot loops and startup freezes need a bounded-time safe state** (GE 2012, Tempus 2025). Use watchdogs plus A/B fallback, and a hardware-annunciated "monitoring unavailable" state.
4. **Alarm-setting persistence across updates and service is a safety function** (Portrait 2026, Canvas 2024). Settings migration needs V&V.
5. **Alarm pause and off flows are a usability hazard** (MX40 2014, MX400 2026).

These are inferred from the cited recalls.

### Gaps
- No MAUDE searches were done. Several FDA records are known only from search summaries or secondary aggregators. None of the found recalls named a specific OS (Linux, VxWorks, Windows) as root cause.

## Q5. AI and analytics on the bedside unit versus a separate server

### Takeaway
Rule-based early warning scores (EWS/NEWS2/MEWS) are computed on the monitor itself in some products: GE B105/B125, and Philips IntelliVue Guardian at point of care. Hospital-wide deterioration alerting is normally a separate, EHR-integrated server layer. I found no vendor documentation describing how bedside analytics are isolated from core monitoring.

### Cited Findings
- Philips IntelliVue Guardian "automatically acquires vital signs, calculates an early warning score, displays it at the point of care, and notifies responsible caregivers". It supports single-parameter, modified, and pediatric body-systems EWS ([Philips IntelliVue Guardian](https://www.philips.com/healthcare/clinical-solutions/intellivue-guardian-solution); [Philips EWS](https://www.philips.com/healthcare/clinical-solutions/early-warning-scoring)).
- GE B105/B125 monitors can produce NEWS2 scores, providing "a simple bedside automated way to calculate and record NEWS score" ([GE NEWS2 guide](https://www.gehealthcare.co.uk/-/jssmedia/eb5763f68dc848b19db5af6c08b62ce8.pdf), search snippet).
- NICE MIB205 describes deterioration-alert systems that "integrate with electronic health record (EHR) systems to remotely monitor ... physiological parameter data directly from bedside patient monitors". The alerting layer is usually supplied by hospital IT ([NICE MIB205](https://www.nice.org.uk/advice/mib205/chapter/The-technology)).
- Spacelabs lists "Rothman Index Trend" among its products, a server-side acuity score ([Spacelabs site navigation](https://spacelabshealthcare.com/products/security/security-advisories-and-archives/urgent-11-vulnerability-in-vxworks-ipnet-service/)). How it is deployed was not verified.
- The closest existing isolation pattern is the Philips MX800 "realtime system" with a Windows iPC sharing the display. Third-party or enterprise apps run on a separate PC, not inside the monitoring OS ([Philips MX800 user manual](https://cdn.shopify.com/s/files/1/0579/5374/7139/files/Philips_IntelliVue_MX800_user_manual.pdf)).

### Inferences
- Industry precedent for a non-essential compute workload on the bedside unit (iPC, XDS) is a **physically separate processor and OS** that only shares the display. For an on-device LLM/NPU on a single RK3588, the equivalent would be strict partitioning: dedicated cores, MMU/IOMMU isolation of NPU DMA, and a priority-ceiling on the display compositor. The alarm path must never wait on the AI partition, and the AI's output would be advisory (non-alarming). **Inferred design guidance, not observed vendor practice.**

### Gaps
- Not found: any shipping bedside monitor running ML or LLM inference locally (as opposed to rule-based EWS). Also not found: vendor documentation of the isolation between EWS computation and core alarms, and Edwards HPI, Masimo Halo or Mindray analytics placement (not searched).
