# Software segregation, freedom from interference and real-time platform options for a Class C ICU monitor (NexusAI OS on RK3588)

Research date: 2026-11-17. Context: a bare-metal Rust `no_std` kernel on an RK3588 (4x A76 + 4x A55), cooperative scheduler, one address space, currently all IEC 62304 Class C because nothing is segregated. The aim is to isolate sensor acquisition and standard alarms from LLM/NPU, GUI and networking.
Source-quality legend: [STD] standard text or primary regulator; [VENDOR] vendor marketing or self-declared claim; [SECONDARY] consultancy, press or blog; [ACAD] peer-reviewed or arXiv.

## Q1. IEC 62304 §4.3 / §5.3.5 segregation: what counts as "effective", how regulators view it, software-only vs hardware

### Takeaway
IEC 62304:2006+A1:2015 requires the manufacturer to identify the segregation that is essential to risk control and to show that it is effective. The standard's only worked example is separate processors, and that example sits in an informative note. Software segregation (MMU/hypervisor) is therefore allowed, but the manufacturer carries the burden of proof. Consultancies say segregation on one processor is "more difficult to justify" and that downclassifying a whole system in practice means independent hardware. Edition 2 of the standard is still a draft (publication forecast for 2028). It replaces A/B/C with two "process rigour levels" and keeps the requirement that components be "sufficiently separated".

### Cited Findings
- §5.3.5 [Class C] text: "The MANUFACTURER shall identify the segregation between SOFTWARE ITEMS that is essential to RISK CONTROL, and state how to ensure that the segregation is effective." NOTE: "An example of segregation is to have SOFTWARE ITEMS execute on different processors." The note is informative, so separate processors are an example, not a requirement [STD] — [IEC 62304 Ed 1.1 consolidated text (unofficial copy)](https://po-files.ks3-cn-beijing.ksyun.com/5f445d6af346fb3c83c3de37_6a3c46d361fc.pdf)
- After the 2015 amendment, the standard accepts "any mechanism that prevents one SOFTWARE ITEM negatively affecting another" as segregation. The amendment's intent is that the means are not restricted to hardware [SECONDARY, tool vendor] — [LDRA white paper](https://ldra.com/wp-content/uploads/2023/08/Ease_the_Heartache_of_Medical_Device-Software-Certifcation_v2.pdf)
- §4.3 default: a software system takes the class of its highest-classified item unless documented segregation justifies lower classes for some items [SECONDARY] — [CASRAI IEC 62304 classification guide](https://casrai.org/guides/iec-62304-software-safety-classification)
- Johner Institut says: "segregation boundaries that only exist logically can consistently be undermined via the operating system/memory." It also says: "A software item that runs on its own/independent processor and memory area is usually sufficiently segregated." And: "It is more difficult to justify that various software components that run on a processor are sufficiently segregated." [SECONDARY, consultancy] — [Johner Institut: Software segregation](https://blog.johner-institute.com/iec-62304-medical-software/segregation-from-software-components/)
- Johner Institut: "If you want to downclassify an entire software system, IEC 62304 requires independent hardware." This is the consultancy's interpretation. The standard's wording only gives separate processors as an example (see the LDRA reading above), so the two sources conflict on whether hardware is mandatory — [Johner Institut](https://blog.johner-institute.com/iec-62304-medical-software/segregation-from-software-components/); contrasted with [LDRA](https://ldra.com/wp-content/uploads/2023/08/Ease_the_Heartache_of_Medical_Device-Software-Certifcation_v2.pdf)
- Johner examples:
  - A watchdog-type check in an independent process is "likely sufficient" for a deadlock.
  - A second component cross-checking a dose calculation protects against logic errors, but it is not segregated if the first component can crash it, for example through a buffer overflow. This is a common-cause argument.
  - Johner also warns: "Do not overestimate the time you save by assigning software (items) to safety class B instead of the default class C."
  - [SECONDARY] — [Johner Institut](https://blog.johner-institute.com/iec-62304-medical-software/segregation-from-software-components/)
- Segregation claimed as a risk control has to be verified, for example by integration testing under fault conditions. A segregation claim without that verification will not be accepted as a basis for downgrading the class [SECONDARY] — [MDRegulatory: IEC 62304 verification](https://mdregulatory.com/iec-62304-software-verification/)
- Paraphrased definition: segregation is effective when the combined items keep their function and provide adequate risk control even under adverse conditions [SECONDARY] — [congenius: How to achieve effective software segregation](https://congenius.ch/how-to-achieve-effective-software-segregation/amp/)
- FDA does not recognise IEC 62304 safety classes as such. It applies its own risk-based documentation levels [SECONDARY] — [Johner Institut](https://blog.johner-institute.com/iec-62304-medical-software/segregation-from-software-components/)
- FDA "Content of Premarket Submissions for Device Software Functions" (final, June 2023):
  - It supersedes the 2005 guidance and replaces Minor/Moderate/Major with Basic and Enhanced documentation levels.
  - Enhanced applies if failure of any device software function could present "a hazardous situation with a probable risk of death or serious injury."
  - Both levels require a system and software architecture diagram (an appendix gives examples). The Software Design Specification goes into the submission only at Enhanced level.
  - [SECONDARY summaries of the FDA document] — [AABB regulatory update](https://www.aabb.org/news-resources/news/article/2023/06/28/regulatory-update-fda-issues-new-guidance-related-to-device-software-functions); [Ketryx](https://llm.ketryx.com/content/blog/the-latest-june-2023-changes-to-the-fdas-new-premarket-submission-guidance.html); [ProPharma](https://www.propharmagroup.com/thought-leadership/fdas-updated-software-guidance)
- IEC 62304 Edition 2 (draft):
  - The title changes to "Health software".
  - A/B/C are replaced: "two software process rigour levels (PRL I and PRL II) are introduced."
  - Classification can apply per component, and "As before, it must be clearly demonstrated that these components are sufficiently separated from one another."
  - Architecture and architecture-verification requirements become more detailed.
  - The normative links to ISO 13485 and ISO 14971 are dropped.
  - CD2 was expected in August 2026 [SECONDARY, VDE] — [VDE: New draft IEC 62304 Ed 2](https://www.vde.com/topics-en/health/expertise/iec-62304-edition-2-changes)
- Ed 2 timeline sources conflict:
  - One source says FDIS began 22 May 2026, with publication in late 2026 or early 2027 — [intuitionlabs](https://intuitionlabs.ai/articles/iec-62304-edition-2-medical-software-changes)
  - Later sources say it is still at CD stage, with IEC forecasting publication on 26 October 2028 — [QuickBird Medical](https://quickbirdmedical.com/en/news/iec-62304-edition-2-august-2026/); [qarapulse](https://qarapulse.com/en/resources/iec-62304-edition-2-revision/)
  - The later sources are the more recent. EU harmonisation under MDR would come even later.

### Inferences
- For the NexusAI design, segregation on one SoC (MMU, EL2 hypervisor, separate cores) is permitted by the standard text. It would, however, need a documented and verified freedom-from-interference argument covering memory, time (CPU, caches, DRAM, interconnect, NPU DMA/IOMMU) and common-cause failures (shared kernel, shared allocator, shared watchdog, panic path). The current architecture has a single address space, a cooperative scheduler and a single panic path that resets everything. It cannot support any segregation claim today, so system-wide Class C is the only defensible position.
- The lowest-risk regulatory route is a separate safety MCU that runs acquisition and the standard alarms. It matches the standard's own example and the consultancies' "usually sufficient" language, and it lets the RK3588 software (LLM, GUI, network) be argued down to Class B or A. Those classes still need hazard analysis showing that a failure of the AP cannot lead to harm. Examples of such failures are a missed alarm display or wrong numbers on the GUI. Display of alarms on the AP-driven screen is usually still safety-relevant (see Gaps).
- Ed 2's move to PRL levels does not remove the separation burden. An architecture designed now around a hardware split should map cleanly to PRL II for the safety part.

### Gaps
- I did not obtain the primary FDA guidance PDF text on architecture and independence wording. FDA does not appear to define "segregation" explicitly, but this was not verified.
- No notified-body position paper on hypervisor-based segregation for Class C was found (for example from TÜV SÜD, BSI or the Team-NB position papers).
- AAMI TIR57/TIR97 and IEC 80001-1 address security and network risk, not intra-device segregation. No source found ties them to segregation.
- No IMDRF document on segregation was found.
- IEC 60601-2-49 (multifunction patient monitors) and IEC 60601-1-8 (alarm systems) were not covered. They govern alarm-signal requirements, including alarm-system failure behaviour, and should be checked separately.

## Q2. Architectural options: separate MCU vs hypervisor/partitioning vs single certified RTOS; multicore interference

### Takeaway
Hypervisors pre-certified to IEC 62304 Class C exist, notably QNX Hypervisor for Safety [VENDOR]. Open static-partitioning hypervisors (Jailhouse, Bao, Xen dom0less, seL4-based) have no medical certification. On a multicore application SoC, the timing interference through shared L3/DSU cache, DRAM controller and interconnect is the hard part. Avionics guidance (CAST-32A, then AMC 20-193 / AC 20-193) treats it as a first-class certification objective. Measurements show that cache partitioning alone does not remove it. A separate MCU avoids that whole analysis.

### Cited Findings
- **QNX Hypervisor for Safety:**
  - Pre-certified by TÜV Rheinland to ISO 26262 ASIL D, IEC 61508 SIL 3 and IEC 62304 Class C [VENDOR] — [BlackBerry QNX Hypervisor for Safety](https://blackberry.qnx.com/en/products/safety-certified/qnx-hypervisor-for-safety); [QNX medical](https://qnx.software/en/industries/medical-devices)
  - Class C was first announced with version 2.2 in 2022 — [eeNews Europe](https://www.eenewseurope.com/en/hypervisor-software-speeds-development-of-secure-medical-devices); [Canadian Healthcare Technology 2022](https://www.canhealth.com/2022/05/04/blackberry-strengthens-medical-device-software/)
  - Version 8.0 is reported as ASIL D / SIL 4 / Class C [SECONDARY, unverified] — [rallies.ai](https://rallies.ai/news/blackberrys-qnx-hypervisor-80-achieves-asil-d-safety-certification-wins-auto-and-medical-orders)
  - Vendor positioning: non-safety guests (Linux, Android) in VMs, so "you can focus your certification efforts and funds on certifying only your safety-critical components." Its C/C++ toolchains are classified TCL3/T3 for Class C [VENDOR] — [BlackBerry QNX](https://blackberry.qnx.com/en/products/safety-certified/qnx-hypervisor-for-safety)
- **PikeOS (SYSGO):** a separation-kernel-based hypervisor, developed according to DO-178C, ISO 26262 and IEC 61508. IEC 62304 is listed among its target standards [VENDOR/ACAD] — [Separation kernel overview](https://en.wikipedia.org/wiki/Separation_kernel); [PikeOS formal API spec](https://www.researchgate.net/publication/312829128_Formal_API_Specification_of_the_PikeOS_Separation_Kernel)
- **INTEGRITY-178B (Green Hills):** the first separation kernel certified against the NSA SKPP, in September 2008. No source was found on INTEGRITY Multivisor medical certification [ACAD] — [Survey on separation kernels](https://arxiv.org/pdf/1701.01535)
- **seL4:** formal functional-correctness proof applies to the actual C code (about 8.8k LoC in the cited survey). It can be configured as a separation kernel. These are security and correctness proofs, not an IEC 62304 certificate [ACAD] — [Survey on formal verification of separation kernels](https://arxiv.org/pdf/1508.07066)
- **Static partitioning hypervisors on Arm (Jailhouse, Xen dom0less, Bao, seL4 CAmkES VMM):** an empirical comparison found that inter-VM interference through shared caches and memory significantly degrades performance and interrupt latency. Cache colouring mitigates this but has its own costs. None of these hypervisors is safety-certified [ACAD] — [Martins et al., "Shedding Light on Static Partitioning Hypervisors for Arm-based Mixed-Criticality Systems"](https://arxiv.org/pdf/2303.11186). See also virtualization certification gaps in automotive: [Certify the Uncertified](https://arxiv.org/pdf/2205.12596)
- **AMC 20-193 / AC 20-193** (the successor of CAST-32A):
  - Interference arises from shared hardware or software resources. The planning objectives require identifying those shared resources and how they are allocated.
  - A component whose interference is mitigated, for example through robust partitioning at platform level, can be verified separately [ACAD summary of the guidance] — [arXiv 2406.12346](https://arxiv.org/pdf/2406.12346)
  - Identifying interference channels early is a key activity [VENDOR] — [Wind River/Rapita white paper](https://windriver.com/sites/default/files/2024-10/656381-mitigation-of-interference-in-MC-processors.pdf)
- **Cache partitioning is not enough:**
  - Yun and Valsan measured up to 14x slowdown on out-of-order cores even with cache partitioning applied — [OSPERT 2015](https://people.mpi-sws.org/~bbb/events/ospert15/pdf/ospert15-p45.pdf)
  - MSHRs and write-back buffers remain contention points after partitioning — [Yun et al. 2024](https://www.ittc.ku.edu/%7Eheechul/papers/understanding-rage2024-paper.pdf)
  - Per-core DRAM bandwidth regulation misses bank-level interference — [arXiv 2603.26054 (2026)](https://arxiv.org/html/2603.26054v1) [ACAD]
- **Arm MPAM** (specified 2017) provides cache-capacity and memory-bandwidth partitioning and monitoring, analogous to Intel CAT/MBA [ACAD] — [BU RTNS'22 "A Closer Look at RDT"](https://cs-people.bu.edu/rmancuso/files/papers/CloserLookRDT_RTNS22.pdf); [Yun 2024](https://www.ittc.ku.edu/%7Eheechul/papers/understanding-rage2024-paper.pdf)
- Accelerators such as GPUs and NPUs add further interference channels, because their DMA traffic contends on the same interconnect and DRAM. AMC 20-193 style analysis is being extended to them [ACAD] — [arXiv 2406.12346](https://arxiv.org/pdf/2406.12346)
- **Single-certified-RTOS option:** an RTOS cannot itself be "IEC 62304 certified" as a product, because IEC 62304 only supports certification of the final product. RTOS evidence packs feed the device file [VENDOR statement] — [WITTENSTEIN SAFERTOS certification page](https://www.highintegritysystems.com/safertos/certification-and-standards/)

### Inferences
- **Option (a) separate safety MCU** (for example a Cortex-M4/M7/R5-class part with its own clock, supply supervision, watchdog, sensor front-ends and alarm audio):
  - It removes cache, DRAM and NPU-DMA interference by construction.
  - It matches the IEC 62304 example and the consultancy guidance.
  - The AP and its software can then be argued at a lower class, provided the AP cannot suppress or falsify alarms. That requires the MCU to drive an independent alarm annunciator (buzzer/LED) and to detect a stale or hung GUI via the heartbeat (Q5).
  - Cost: second firmware, BOM, IPC protocol.
  - This is the conventional architecture for patient monitors, but no source here documents specific vendors' internals (see Gaps).
- **Option (b) hypervisor on RK3588:**
  - RK3588's A76/A55 implement Armv8.2-A. MPAM is an Armv8.4 extension, so MPAM is very likely unavailable (to be verified against the RK3588 TRM and the DSU-AE docs).
  - Cache partitioning would therefore have to rely on DSU L3 way-partitioning (if exposed) or page colouring.
  - DRAM bandwidth regulation would need PMU-based throttling (MemGuard-style). The NPU, GPU and VOP2 DMA masters cannot be throttled per core at all.
  - The project already has RKNPU IOMMU isolation, but that is spatial isolation only. Timing isolation from NPU DMA bursts is unaddressed.
  - Commercial pre-certified options (QNX Hypervisor for Safety, PikeOS, INTEGRITY) would require abandoning or porting the Rust kernel as a guest. A home-grown EL2 hypervisor would itself be Class C SOUP-free code needing full Class C evidence.
- **Option (b') AMP / reserved core** (for example Zephyr or a small Rust RTOS on one A55 via remoteproc/OpenAMP): this still shares the DSU L3, DRAM, power domains, PMIC, clocks and reset with the AP side. Common-cause failures such as a PMIC brown-out, a thermal trip or an SoC-wide watchdog reset defeat the separation, so it is weaker than (a).
- **Option (c) a single certified RTOS hosting everything:** this does not solve segregation. It only replaces the in-house kernel with a SOUP that has evidence, and the LLM/GUI would still sit at Class C unless the RTOS provides spatial and temporal partitioning (for example QNX or INTEGRITY process isolation). Even then, the multicore interference analysis remains.

### Gaps
- No public source was found documenting the internal safety architecture (dedicated safety MCU vs single SoC) of commercial ICU monitors such as Philips IntelliVue, GE CARESCAPE or Dräger Infinity.
- No public evidence was found of QNX Hypervisor for Safety, PikeOS or INTEGRITY being used in a cleared patient monitor. Vendors' medical pages claim deployments generically [VENDOR].
- RK3588-specific information was not found: MPAM support, DSU L3 partitioning registers, and a Rockchip functional-safety manual (none is believed to exist, because RK3588 is not a safety-rated SoC).
- INTEGRITY Multivisor and Xen safety certification (the Xen FuSa SIG) were not covered by the results.

## Q3. Certified RTOS options for a safety MCU (IEC 62304 artifacts, licensing)

### Takeaway
Off-the-shelf choices with TÜV-backed IEC 61508 SIL 3 and IEC 62304 Class C evidence exist:
- SAFERTOS (SIL 3 and ASIL D TÜV SÜD; Class C via a DHF pack)
- embOS-Safe (TÜV SÜD SIL 3 + Class C, later ASIL D)
- QNX OS for Safety (Class C, TÜV Rheinland)
- ThreadX: historically SIL 4 / Class C (SGS-TÜV Saar), but certificate transfer to Eclipse was murky as of 2024
- Zephyr: only IEC 61508 "concept approval", still not certified as of late 2026

### Cited Findings
- **SAFERTOS (WITTENSTEIN high integrity systems):**
  - First TÜV SÜD certification in 2007 to IEC 61508-3 SIL 3. Also ISO 26262-6 ASIL D.
  - Medical support is via a Design History File (DHF) per processor/compiler combination, with an EN 62304 and ISO 14971 compliance matrix.
  - Additional TÜV SÜD certification for a specific processor/compiler can be purchased separately [VENDOR] — [WHIS certification page](https://www.highintegritysystems.com/safertos/certification-and-standards/); [Design Assurance Pack](https://www.highintegritysystems.com/safertos/design-assurance-pack/); [Electronic Specifier](https://electronicspecifier.com/design-automation/-wittenstein-safertos-design-assurance-pack-simplifies-medical-device-certification-in-the-us-and-eu)
  - The claim of an "independent TÜV SÜD assessment for IEC 62304 Class C" appears on vendor pages without a certificate number [VENDOR, unverified].
- **embOS-Safe (SEGGER):**
  - TÜV SÜD certified to IEC 61508 SIL 3 and IEC 62304 Class C (announced February 2018). The current product page adds ISO 26262 ASIL D.
  - The certification kit includes the certificate and a safety manual. Functional safety management was done with Embedded Office. The API is identical to embOS [VENDOR] — [SEGGER news 2018](https://www.segger.com/news/segger-announces-embos-safe-the-sil-3-certified-rtos-for-safety-critical-applications/); [embOS-Safe product page](https://www.segger.com/embos-safe); [INDES distributor](https://www.indes.com/en/products/515_embOS-Safe-Certified_RTOS_for_Functional_Safety/)
- **Eclipse ThreadX:**
  - The former Azure RTOS core components were certified by SGS-TÜV Saar to IEC 61508 SIL 4. Microsoft was to contribute the IEC 62304 and other artifacts to the Eclipse ThreadX Working Group [STD-adjacent FAQ] — [Eclipse ThreadX FAQ (Apr 2024)](https://threadx.io/announcement-faq)
  - A 2024 mailing-list reply says the 6.1-series certifications were "awaiting the official transfer" from Microsoft. Access to the documentation requires Eclipse Foundation and working-group membership — [threadx-dev list](https://www.eclipse.org/lists/threadx-dev/msg00018.html)
  - A developer reported being unable to find the safety manual or certificate — [threadx-dev list](https://www.eclipse.org/lists/threadx-dev/msg00017.html)
  - Wikipedia lists SIL 4 / IEC 62304 Class C / ASIL D / EN 50128 SW-SIL 4 (SGS-TÜV Saar) plus a UL 60730/60335/1998 certification — [Wikipedia ThreadX](https://Www.Wikipedia.org/wiki/Threadx); [Automation.com UL announcement](https://www.automation.com/article/express-logic-threadx-rtos-earns-ul-safety-certifi)
  - The current 2026 certificate status for ThreadX under Eclipse was not confirmed.
  - The ThreadX licence is MIT since the Eclipse move, so it is free to use. The safety artifacts are gated by membership (see the FAQ above).
- **RTOSX** (a commercial ThreadX-derived alternative) announced IEC 61508 SIL 4 / IEC 62304 Class C certification of its kernel in January 2025 [VENDOR] — [BusinessWire](https://businesswire.com/news/home/20250128139632/en/RTOSX-Announces-RTOSX-KERNEL-Functional-Safety-Certification-to-Give-Developers-an-Industrial-Grade-Certifiable-Alternative-to-Eclipse-ThreadX)
- **Zephyr:**
  - Written concept approval for IEC 61508 certification of a kernel subset was achieved in 2024. The target is SIL 3 / SC 3, with a defined subset covering scheduling, IPC and memory management. ISO 26262 is planned afterwards — [Zephyr Safety Overview](https://docs.zephyrproject.org/latest/safety/safety_overview.html); [Linux Foundation press](https://www.linuxfoundation.org/press/doulos-honda-hubble-network-iar-inovex-and-microchip-technology-join-the-zephyr-project-as-it-gets-closer-to-safety-certification)
  - Embedded World 2026 talk: "Zephyr's Roadmap to a Pre-Certified Kernel" — [inovex](https://www.inovex.de/en/?p=66655)
  - Open challenges include requirements-to-test traceability. Learnings were presented at OSS Japan in December 2025 — [OSSJ 2025 slides](https://hosted-files.sched.co/ossjapan2025/ca/20251209%20OSSJ%20Zephyr%20Learnings%20from%20Working%20on%20Safety%20Certification%20in%20the%20Open.pptx.pdf); [CEUR-WS paper](https://ceur-ws.org/Vol-4184/paper6.pdf)
  - The 2019 announcement had targeted SIL 3 much earlier, so the schedule has slipped repeatedly — [Zephyr 2019](https://www.zephyrproject.org/zephyr-project-rtos-first-functional-safety-certification-submission-for-an-open-source-real-time-operating-system/)
  - Status as of late 2026: not certified.
- **QNX OS for Safety:** certified to IEC 62304 Class C (TÜV Rheinland) [VENDOR]. It is a heavier, MMU-class OS that suits an application processor more than a small MCU — [QNX medical](https://qnx.software/en/industries/medical-devices)
- **PX5:** PX5 NET earned a TÜV functional safety certification, completing that company's certified stack [VENDOR/press] — [EEJournal](https://www.eejournal.com/industry_news/px5-net-earns-tuv-functional-safety-certification-completing-the-companys-certified-embedded-software-stack/)

### Inferences
- For a Rust-first team the plausible MCU routes are:
  - (i) A tiny bare-metal superloop or RTIC-style firmware under Ferrocene. This has no RTOS SOUP, and all code becomes the device's own Class C software.
  - (ii) A C RTOS such as SAFERTOS or embOS-Safe with Rust application code over FFI. This gives certified scheduling SOUP but mixes languages.
- For acquisition plus alarms, a static, interrupt-driven design (RTIC's SRP model) is small enough that an RTOS may not be needed.
- SAFERTOS and embOS-Safe are commercially licensed, with per-project or per-processor fees. The DHF/certification pack is processor- and compiler-specific, so the choice of MCU and compiler must match an available pack.

### Gaps
- No pricing figures were found for SAFERTOS, embOS-Safe, QNX or INTEGRITY. All are quote-based.
- µC/OS (now Silicon Labs and open-sourced via Weston Embedded/Cesium) safety status was not found in searches.
- INTEGRITY RTOS IEC 62304 status was not found.
- The current Eclipse ThreadX certificate validity in 2026 is unconfirmed. Check the SGS-TÜV Saar certificate database.

## Q4. Rust for safety-critical MCU firmware

### Takeaway
Ferrocene (Ferrous Systems) is the qualified Rust toolchain:
- Qualification covers ISO 26262 ASIL D, IEC 61508 SIL 3 (vendor now says "SIL 3 with support toward SIL 4") and IEC 62304 Class C (TÜV SÜD, January 2025).
- A certified subset of `core` exists for IEC 61508 SIL 2 and ISO 26262 ASIL B. It grew to 5,169 functions in 26.02.
- No certified `core` subset for IEC 62304 was found.

RTIC and Embassy are not qualified. No public evidence of a cleared medical device running Rust was found.

### Cited Findings
- Ferrocene was announced as the first Rust toolchain to achieve IEC 62304 Class C qualification (January 2025) [VENDOR press] — [BusinessWire](https://www.businesswire.com/news/home/20250114192138/en/Ferrocene-Becomes-First-Rust-Toolchain-to-Achieve-IEC-62304-Qualification); [eeNews Europe](https://www.eenewseurope.com/en/first-rust-toolchain-qualified-for-medical-devices/); [Today's Medical Developments](https://www.todaysmedicaldevelopments.com/news/ferrocene-becomes-first-rust-toolchain-to-achieve-iec-62304-qualification/)
- The current vendor wording is "ISO 26262 (ASIL D), IEC 61508 (SIL 3 with support for customer certification toward SIL 4), and IEC 62304 (Class C)" [VENDOR] — [ferrocene.dev](https://ferrocene.dev/); [Ferrocene industries](https://ferrocene.dev/industries/)
- Older sources say "SIL 4" — [Ferrocene GitHub README](https://github.com/ferrocene/ferrocene/blob/main/README.md); [arXiv 2405.18135](https://arxiv.org/pdf/2405.18135). The vendor pages are newer, so they take precedence.
- Certified `core` subset:
  - First certified in 25.11 (IEC 61508 SIL 2) — [Ferrocene 25.11.0](https://ferrous-systems.com/blog/ferrocene-25-11-0/); [The Register, Dec 2025](https://www.theregister.com/software/2025/12/04/rust-core-library-partly-polished-for-industrial-safety-spec/2126404)
  - 26.02 extended it to ISO 26262 ASIL B and increased the certified functions from 2,903 to 5,169 — [Ferrocene 26.02.0](https://ferrous-systems.com/blog/ferrocene-26-02-0/)
  - No IEC 62304 certification of the core subset was found. Under IEC 62304, `core` would be handled as SOUP or as the manufacturer's own code.
- Ferrocene 26.08 adds qualified Armv8-A and x86-64 targets for QNX SDP 8.0, with `std` support. The QNX 8 Manual is public [VENDOR/press, 2026-11-17] — [BusinessWire via FinancialContent](https://www.financialcontent.com/article/bizwire-2026-11-17-ferrous-systems-brings-safety-qualified-rust-toolchain-to-qnx-sdp-80); [daily.dev](https://daily.dev/posts/ferrocene-26-08-0-now-live--5hx8zffha)
- A secondary blog claims synchronous Rust is "the certified path" and async is an open question for certified products. This is relevant to Embassy, which is async-based [SECONDARY, single source] — [SoftwareSeni](https://www.softwareseni.com/rust-in-safety-critical-software-iec-61508-iec-62304-and-the-end-of-misra-c/)
- Claims of medical companies shipping all-Rust product code appear in marketing blogs but are unverified [SECONDARY] — [Yalantis](https://yalantis.com/blog/rust-for-medical-devices/)

### Inferences
- A Rust safety MCU firmware built with Ferrocene, using a minimal `core` surface (ideally within the certified subset) and no `alloc`, would be a credible Class C path.
- RTIC (sync, SRP-based, statically analysable) aligns better with certification arguments than Embassy (async executor). Either would be treated as SOUP or own code needing Class C verification.
- The existing NexusAI kernel is built on the upstream rustc 1.95 toolchain, not Ferrocene. For Class C evidence on any retained AP-side safety code, a tool-qualification argument (IEC 62304 has no explicit tool qualification clause, but notified bodies expect tool validation) or a switch to a Ferrocene release would be needed.

### Gaps
- No primary source was retrieved on AdaCore GNAT Pro for Rust's qualification status in 2026.
- No primary source was retrieved on the Safety-Critical Rust Consortium's outputs (for example coding guidelines). It was founded in 2024 under the Rust Foundation, but no 2026 deliverable was verified.
- RTIC and Embassy have no qualification or certification evidence; none was found.
- No FDA-cleared or CE-marked medical device publicly documented as using Rust firmware was found.

## Q5. Inter-processor communication safety: black channel, mechanisms, residual error, heartbeats

### Takeaway
Under the black-channel principle (IEC 61784-3, referenced from IEC 61508-2 §7.4.11), the transport (SPI/UART/shared RAM/mailbox between the MCU and the RK3588) is treated as untrusted. A safety layer at both ends must detect all eight error types:
- corruption
- unintended repetition
- incorrect sequence
- loss
- unacceptable delay
- insertion
- masquerade
- addressing

The standard measures are a CRC sized for the frame length, sequence/monitoring numbers, a timeout with receipt feedback, and source/destination identifiers. They must keep the residual error rate below the SIL-dependent limit.

### Cited Findings
- IEC 61784-3 requires countermeasures so that the residual error rate is below a reference value fixed per SIL. Bit error rate is an input, with an example of about 10^-4 [SECONDARY, patent text] — [USPTO patent 11677495](https://image-ppubs.uspto.gov/dirsearch-public/print/downloadPdf/11677495)
- The error taxonomy is corruption, loss, delay, insertion, repetition, incorrect sequence, masquerade and addressing. The safety measures and their mapping are:
  - sequence/monitoring number for incorrect sequence
  - sequence plus timeout for repetition
  - timeout with receipt for loss and delay
  - ID set for masquerade and addressing
  - CRC data-integrity check for corruption
  - [STD-derived, OPC UA Safety] — [OPC UA Safety v1.04](https://reference.opcfoundation.org/Safety/v104/docs/?r=23&t=1); [OPC 10000-15 §5.3 Safety measures](https://reference.opcfoundation.org/specs/OPC-10000-15/5.3)
- The CRC polynomial must be chosen for the intended frame length so that the residual probability of undetected corrupt packets meets the limit. IEC 61784-3:2021 §5.8 covers residual error modelling, and Annex B is the normative CRC channel model. AMD1 (2024) revises the total-residual-error and SIL relationship [STD ToC] — [IEC 61784-3:2021 sample](https://cdn.standards.iteh.ai/samples/101632/159272983310479996f1e45997303a77/IEC-61784-3-2021.pdf); [iTeh catalog](https://standards.iteh.ai/catalog/standards/iec/aa74bc5e-4491-4f72-bb0e-49b363ba70f9/iec-61784-3-2021); [VDE preview ed4.1](https://www.vde-verlag.de/iec-normen/preview-pdf/info_iec61784-3{ed4.1}en.pdf)
- PFH contribution framing: the black channel's failure rate multiplied by the conditional residual error probability gives the safety function's PFH contribution. A black channel with more than one error per safety error interval makes the function unusable [STD-derived] — [OPC UA Safety](https://reference.opcfoundation.org/Safety/v104/docs/?r=23&t=1)
- Background on the hidden safety network (dated 2012) — [Control Design](https://www.controldesign.com/articles/2012/verhappen-the-hidden-safety-network)

### Inferences
- **Recommended MCU to AP link design:**
  - Fixed-length frames with source and destination IDs and a protocol version.
  - A monotonic 32-bit sequence number.
  - A message-type and session ID that changes on every reboot, to catch stale or replayed frames after an AP reset.
  - A CRC-32 with a polynomial picked for the frame length (Koopman's tables give Hamming distance per length). It must be separate from any link-layer CRC (UART parity, SPI hardware CRC), because the black channel may include it.
  - A receiver-side timeout of roughly 2 to 3 expected periods, plus a watchdog.
  - A residual error calculation per IEC 61784-3 §5.8 / Annex B using the assumed BER (10^-2 worst case is often used for black channel analysis; verify in the standard).
- **Mutual heartbeat pattern:**
  - The MCU is the safety master and keeps its own independent hardware watchdog and alarm annunciator.
  - The AP sends a periodic "GUI alive plus last-rendered-alarm-state echo" frame. If the echo is missing, late or mismatched, the MCU escalates to a local audible/visual alarm, which satisfies alarm-system-failure requirements in the IEC 60601-1-8 spirit (to verify).
  - The MCU may assert the AP's reset line, but must never depend on the AP to raise an alarm.
  - The AP's own watchdog (the existing kernel watchdog) is defence in depth, not a safety measure.
- Data flowing from the MCU to the AP (waveforms, numerics) for display also needs end-to-end checks. Wrong numbers on screen are a hazard. Consider an MCU-computed CRC over the displayed numerics that the GUI echoes back, so the display chain is verified.

### Gaps
- The exact text of IEC 61508-2:2010 §7.4.11 (white/black channel) was not retrieved. Its reference to IEC 61784-3 is from general knowledge and needs verification against the standard.
- The residual error formula (for example Λ = 3600 · R(Pe) · v · m) and the SIL-specific limits (SIL 3 PFH < 10^-7/h, of which communication typically gets 1%) are not quoted from a primary source here and need verification.
- No medical-specific guidance (for example IEC 60601-1 §14 PEMS or IEC 60601-1-8 alarm-system failure) on inter-processor heartbeats was retrieved.
