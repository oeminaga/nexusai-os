# Timing, alarm and failure-behaviour requirements for ICU multiparameter patient monitors (IEC/ISO standards, as of 2026-11)

Method note: the primary sources reachable without purchase were the iTeh/IEC "sample" PDFs (front matter plus the first clauses of each standard), a Hebrew-annotated mirror of IEC 60601-1-8 clause text (standards.har-el.com), manufacturer IFUs that publish compliance disclosures, and FDA/ASCA listings. The body clauses that hold most of the numbers (2-27 clause 201.12.1.101, 2-30 clause 201.104, 2-61 clauses 201.4.101/102, 1-8 Tables 2 to 4 burst/flash values, 80601-2-49 in full) are paywalled. Where a number is known only from domain knowledge and could not be confirmed against a source in this session, it appears in **Gaps** as "TO VERIFY". Do not use those numbers as requirements until someone checks them against a purchased copy.

## IEC 60601-1-8 (alarm systems): priorities, delays, auditory/visual signals, DAS, presets, logging, power loss

### Takeaway
The current text is IEC 60601-1-8:2006+AMD1:2012+AMD2:2020 (Edition 2.2 consolidated), and FDA recognizes it as #5-131. It does **not** set a hard maximum alarm latency. It defines two delays (condition delay and signal generation delay) and makes disclosure mandatory above thresholds (mean sum > 5 s, maximum sum > 10 s). It requires settings to survive power loss of 30 s or less, and since AMD2 it separates distributed alarm systems with technical confirmation (DAS/CDAS) from information-only systems (DIS). The hard ECG deadlines come from the particular standard 60601-2-27, not from 1-8.

### Cited Findings
- Edition history: the 2nd edition was published 2006 and amended 2012 (AMD1) and 2020 (AMD2). A third edition was "presently targeted for publication sometime after 2024". AMD2 covered a 20-item "short list" — [IEC 60601-1-8:2006/AMD2:2020 sample (iTeh)](https://cdn.standards.iteh.ai/samples/72634/16a0c04b456f4f73a3a93287aaf46f69/IEC-60601-1-8-2006-Amd-2-2020.pdf)
- Definitions (as reproduced in ISO 80601-2-61:2026, sourced to 1-8+A1+A2):
  - **Alarm condition delay** (1-8 cl. 3.2) = "time from the occurrence of a triggering event either in the patient, for physiological alarm conditions, or in the equipment, for technical alarm conditions, to when the alarm system determines that an alarm condition exists".
  - **Alarm signal generation delay** (cl. 3.10) = "time from the onset of an alarm condition to the generation of its alarm signal(s)".
  - Alarm paused (3.5), audio paused (3.13) and alarm preset (3.6) are also defined there.
  - Source: [ISO 80601-2-61:2026 sample (iTeh)](https://cdn.standards.iteh.ai/samples/iso/iso-80601-2-61-2026/c0eac21c3ef44bdfac21de0071b7ca49/iso-80601-2-61-2026.pdf)
- **6.4.1 disclosure thresholds:**
  - If the sum of the **maximum** alarm condition delay and the **maximum** alarm signal generation delay is **> 10 s**, the statistics of each distribution (or of the sum) shall be disclosed in the IFU.
  - If the sum of the **mean** delays is **> 5 s**, each delay or the sum shall be disclosed.
  - Compliance is by inspection of the IFU.
  - Source: [Har-El 60601-1-8 cl. 6.4](https://standards.har-el.com/Projects/181701/60601-1-8/html/6-4-Delays.htm); the 10 s rule is also quoted in [Elsmar forum thread on 6.4.1](https://elsmar.com/elsmarqualityforum/threads/iec-60601-1-8-clause-6-4-1-statistics-of-the-distribution-of-the-sum-of-the-maximum-alarm-condition-signal-generation-delay.86901/)
- Commentary on the Har-El page (secondary, not normative): apnea delay is commonly about 20 s, and VF "should be detected within about 4–5 s"; delays should be matched to risk — [Har-El cl. 6.4](https://standards.har-el.com/Projects/181701/60601-1-8/html/6-4-Delays.htm)
- **6.4.2 (AMD2) delays to or from a DIS or DAS:**
  - The IFU shall disclose (a) the delay from alarm-condition onset to the point where its representation leaves the SIGNAL INPUT/OUTPUT PART, and (b) the maximum alarm signal generation delay of the COMMUNICATOR and the method used to determine it, "or the time to determine the generation of the TECHNICAL ALARM CONDITION (see 6.11.2.2.1 b))".
  - Permitted measurement reference points (from/to): onset, signal generation at SOURCE, leaving the SOURCE/INTEGRATOR I/O part, arriving at the INTEGRATOR/COMMUNICATOR I/O part, and signal generation at the COMMUNICATOR.
  - "Compliance is checked by functional testing under maximum load conditions of NORMAL USE."
  - Source: [AMD2 sample](https://cdn.standards.iteh.ai/samples/72634/16a0c04b456f4f73a3a93287aaf46f69/IEC-60601-1-8-2006-Amd-2-2020.pdf)
- **DAS vs DIS (AMD2 definitions):**
  - DAS (3.17) = alarm system across more than one item of equipment "intended for delivery of ALARM CONDITIONS with technical confirmation". "Technical confirmation means that each element … confirms or guarantees the successful delivery of the ALARM CONDITION to the next element", and on failure TECHNICAL ALARM CONDITIONS are created per 6.11.2.2.1.
  - CDAS (3.47) = a DAS that can also receive an OPERATOR response.
  - DIS (3.48) "does not guarantee delivery", "is not intended to notify OPERATORS … as a RISK CONTROL measure" and "is not intended for confirmed delivery".
  - Clause 6.11 was replaced entirely by AMD2. 6.11.1 requires the technical description to disclose the details needed for safe use of a DIS/DAS and refers to IEC 80001-2-5.
  - Source: [AMD2 sample](https://cdn.standards.iteh.ai/samples/72634/16a0c04b456f4f73a3a93287aaf46f69/IEC-60601-1-8-2006-Amd-2-2020.pdf)
- **Auditory signals, Table 4 (AMD2 replacement):**
  - Effective pulse duration t_d: HIGH priority **75 ms to 200 ms**; MEDIUM and LOW **125 ms to 250 ms**.
  - At least one of the four highest-SPL frequency components shall lie in **150 Hz to 1 000 Hz**, with at least four spectral peaks in **150 Hz to 4 000 Hz**.
  - The four largest components "should be within 15 dB of each other".
  - Within a burst, the variation of t_d, x and y "shall not exceed ± 20 %" (Table 3 footnote).
  - A communicator offering more than one auditory set should include at least one set complying with Annex G (the melodic/auditory-icon sounds).
  - Source: [AMD2 sample](https://cdn.standards.iteh.ai/samples/72634/16a0c04b456f4f73a3a93287aaf46f69/IEC-60601-1-8-2006-Amd-2-2020.pdf)
- 6.3.3.2 (AMD2): the HIGH- and MEDIUM-priority sound pressure level range and measurement radius shall be disclosed. The measurement method is: ISO 3744 hemisphere of 1 m radius, 10 microphone positions, LAFmax, type 1 meter (IEC 61672-1), repeated at minimum volume — [AMD2 sample](https://cdn.standards.iteh.ai/samples/72634/16a0c04b456f4f73a3a93287aaf46f69/IEC-60601-1-8-2006-Amd-2-2020.pdf)
- **Visual signals, 6.3.2.2:**
  - Highest-priority indication perceivable "at a distance of 4 m".
  - Specific condition and priority legible "at a distance of 1 m".
  - Colour and flashing are given in Table 2, which could not be read from the source.
  - Source: [Har-El cl. 6.3.2](https://standards.har-el.com/Projects/181701/60601-1-8/html/6-3-2-Visual-Generation.htm)
- **6.5.5 interruptions of 30 s or less:**
  - "When power is lost for less than or equal to 30 s … the ALARM SETTINGS prior to the power loss shall be restored automatically", and this shall be described in the IFU.
  - Test: disconnect for 30 s (−3 s / +0 s) and compare settings.
  - Power covers mains, any internal source exchangeable in normal use, and external batteries.
  - Source: [Har-El cl. 6.5.5](https://standards.har-el.com/Projects/181701/60601-1-8/html/6-5-5-Short-Interruptions.htm)
- **IFU disclosure checklist (Annex B.3)** includes:
  - duration of power loss that causes loss of alarm settings (6.5.4.2);
  - log behaviour after power-down (6.12 b) and after total power loss (6.12 c);
  - alarm/audio-paused interval (6.8.5);
  - reminder signal characteristics (6.8.2);
  - intelligent alarm system changes in delay times (6.2 d);
  - priority of each alarm condition (6.1.2);
  - presets (6.5.1, 6.5.2, 6.5.3.2 c).
  - Source: [Har-El Annex B.3](https://standards.har-el.com/Projects/181701/60601-1-8/html/Annex-B3.htm)
- **6.12 logging:**
  - The log is **optional**. If provided, it "shall log the occurrence and identity of HIGH PRIORITY ALARM CONDITIONS".
  - It *should* log time of occurrence, associated limits, inactivation states, and physiological and technical conditions.
  - The manufacturer shall disclose whether the log is maintained when powered down and what happens to it after a total loss of power "for a finite duration".
  - No retention count or timestamp accuracy is mandated.
  - Source: [Har-El cl. 6.12](https://standards.har-el.com/Projects/181701/60601-1-8/html/6-12-Condition-Logging.htm)
- 6.8.1 (AMD2): during ALARM OFF or ALARM PAUSED the system "may discontinue the processing of signals" for the inactivated conditions, and then cannot log them. AMD2 also revised Table 5 (inactivation states: indefinite and timed acknowledged) — [AMD2 sample](https://cdn.standards.iteh.ai/samples/72634/16a0c04b456f4f73a3a93287aaf46f69/IEC-60601-1-8-2006-Amd-2-2020.pdf)
- 6.5.4.2 (AMD2 note): the operator must be made aware of which retained alarm settings are being restored — [AMD2 sample](https://cdn.standards.iteh.ai/samples/72634/16a0c04b456f4f73a3a93287aaf46f69/IEC-60601-1-8-2006-Amd-2-2020.pdf)
- Home-use cross-reference (secondary): the alarm signal generation delay for remote alarm conditions "shall not exceed 90 s" unless the remote system repeats alarms. This is likely from IEC 60601-1-11; unverified — [MECA alarm standards cross-reference (60601-1.com)](https://60601-1.com/wp-content/uploads/2019/04/meca-alarm-standards-cross-reference-2015-04-01.pdf)
- FDA: recognition #5-131 = IEC 60601-1-8 Edition 2.2 2020-07 consolidated. Edition 2.1 (2012) appears in a 2024 ASCA list near entry 5-76. The 2006 2nd edition was recognized in 2010 (list 024, #5-49/5-55 region) — [FDA ASCA listing](https://www.accessdata.fda.gov/scripts/cdrh/cfdocs/cfstandards/asca-accredited-testing-laboratories.cfm?stds_id=82); [Federal Register 2010-13874](https://www.govinfo.gov/content/pkg/FR-2010-06-10/pdf/2010-13874.pdf)

### Inferences
- Architecture deadline (derived): to avoid disclosing distributions, keep the **mean condition delay plus mean signal generation delay at 5 s or less**, and the **maximum sum at 10 s or less**, for each alarm. For ECG, 2-27 effectively makes 10 s a hard cap on asystole and HR alarms (see the next section).
- The signal generation delay (alarm decided → sound/light) is pure software/IO latency. A budget in the tens of ms is easy, and it should be small next to the condition delay so the budget goes to detection algorithms.
- A central-station or pager link used as a risk control must be a DAS. It needs an end-to-end confirmation protocol (per-hop ack), and loss of confirmation must raise a **technical alarm** within a disclosed time. That implies a link-supervision heartbeat with a bounded timeout on both ends.
- Alarm settings must survive power loss of 30 s or less, so they need non-volatile (or battery-backed) storage written on every change. The log is optional, but whatever it does on power loss must be disclosed.
- The 6.4.2 compliance test runs at "maximum load", so alarm-path timing must be validated in the worst-case CPU and network load scenario.

### Gaps
- Table 2 (visual) and Table 3 (burst) values could not be read from a source. TO VERIFY, from domain knowledge:
  - HIGH priority: red, flashing **1.4–2.8 Hz**, duty cycle 20–60 %.
  - MEDIUM priority: yellow, flashing **0.4–0.8 Hz**, duty cycle 20–60 %.
  - LOW priority: cyan or yellow, constant (on 100 %).
  - HIGH burst: **10 pulses**, pulse spacing t_s 50–125 ms, inter-burst interval 2.5–15 s.
  - MEDIUM burst: **3 pulses**, t_s 125–250 ms, inter-burst 2.5–30 s.
  - LOW: 1–2 pulses, inter-burst > 15 s or no repeat.
  - Pulse rise time 10–20 % of t_d.
- Not retrieved:
  - Clause 6.11.2.2 technical-alarm requirements on DAS communication failure (text paywalled).
  - Any numeric reminder-signal or pause-duration limits. TO VERIFY: 1-8 sets no fixed maximum pause; particular standards may set one, e.g. 2-27/2-49 audio-paused ≤ 2–3 min (unverified).
  - Requirements for interruptions **> 30 s** (domain knowledge: either restore or revert to the default preset, and the behaviour must be disclosed).
- Status of the IEC 60601-1-8 3rd edition in 2026: not confirmed whether it has been published.

## IEC 60601-2-27 (ECG monitoring)

### Takeaway
The current edition is IEC 60601-2-27:2011 (Ed. 3.0) + COR1:2012. ECG applied parts must be **Type CF and defibrillation-proof**, and the equipment must be rated for continuous operation. The essential performance list explicitly includes "Time to alarm for heart rate ALARM CONDITIONS" (208.6.6.2.103) and "TECHNICAL ALARM CONDITIONS indicating inoperable ME EQUIPMENT" (208.6.6.2.104). Manufacturer disclosures show **≤ 10 s** for asystole, low HR and high HR alarms. HR meter response time and VT time-to-alarm are disclosure items with defined test waveforms.

### Cited Findings
- Edition: 3rd edition 2011-03, which cancels and replaces the 2nd edition (2005). A corrigendum was issued May 2012 — [IEC 60601-2-27:2011 sample](https://cdn.standards.iteh.ai/samples/16373/0f7df6b93c8c4364b64fda2df084737d/IEC-60601-2-27-2011.pdf); [COR1:2012 sample](https://cdn.standards.iteh.ai/samples/20099/85bde6eb6d3c43869ba30f862bdb0736/IEC-60601-2-27-2011-COR1-2012.pdf)
- **Table 201.101, essential performance:**
  - defibrillator protection (201.8.5.5.1);
  - interruption of the power supply (201.11.8);
  - protection against depletion of battery (201.11.8.101);
  - essential performance of ME equipment (201.12.1.101);
  - electrosurgery interference (202.6.2.101);
  - **time to alarm for heart-rate alarm conditions (208.6.6.2.103)**;
  - **technical alarm conditions indicating inoperable ME equipment (208.6.6.2.104)**.
  - Source: [2-27 sample](https://cdn.standards.iteh.ai/samples/16373/0f7df6b93c8c4364b64fda2df084737d/IEC-60601-2-27-2011.pdf)
- **201.6.2:** applied parts shall be TYPE CF and DEFIBRILLATION-PROOF. **201.6.6:** classified for CONTINUOUS OPERATION — [2-27 sample](https://cdn.standards.iteh.ai/samples/16373/0f7df6b93c8c4364b64fda2df084737d/IEC-60601-2-27-2011.pdf)
- The standard also covers ECG telemetry systems and transport/ambulance use. Figures cover high-frequency response (201.106), CMRR (201.107), baseline reset (201.108), pacemaker pulse (201.109), T-wave rejection (201.110), and ineffective pacing at HR 30/min with pacer pulses at 80/min (201.112) — [2-27 sample](https://cdn.standards.iteh.ai/samples/16373/0f7df6b93c8c4364b64fda2df084737d/IEC-60601-2-27-2011.pdf)
- **HR meter response time (disclosure):**
  - The manufacturer discloses the maximum time to show a new rate after a step from 80 to 120/min and from 80 to 40/min.
  - It is measured from the first QRS of the new rate to the point where the reading has covered 37 % of the old indication plus 63 % of the new steady-state indication.
  - **VT time-to-alarm** shall be disclosed for waveforms B1 and B2, with alarm limits near 100 and 60/min.
  - Source (search-snippet summary of the standard; paraphrase): [iTeh 2-27 catalogue](https://standards.iteh.ai/catalog/standards/iec/07fdf12a-07ca-436b-b4db-13c957bd6b8c/iec-60601-2-27-2011)
- Manufacturer disclosure (Edan iM50, "complied with IEC 60601-2-27:2011 Sect. 201.7.9.2.9.101 b)"):
  - Asystole alarm **≤ 10 s**, HR low **≤ 10 s**, HR high **≤ 10 s**.
  - HR readings on the arrhythmia test waveforms after 20 s of stabilization: bigeminy 80, slow alternating bigeminy 60, rapid alternating 120, bidirectional systoles 91 bpm (±1).
  - Source: [Edan iM50 manual p. 261](https://www.manualslib.com/manual/2874758/Edan-Im50.html?page=261)
- A Gima monitor discloses a tachycardia alarm time of < 8 s, so vendors disclose different values below the limit — [Gima 35132 manual](https://www.manualslib.fr/manual/366455/Gima-35132.html?page=142)
- Typical product asystole definition: "No QRS is detected for 4 consecutive seconds" (Edan); an academic ICU algorithm also uses a 4 s asystole rule. These are product choices, not the standard — [Edan manual](https://dentaled.com/wp-content/uploads/EDAN-User-Manual.pdf); [arXiv 1709.03562](https://arxiv.org/pdf/1709.03562)

### Inferences
- Hard deadline: from onset of asystole (or of a HR step across a limit), the alarm must be annunciated **within 10 s**. A typical design spends about 4 s on the detection window and leaves the rest for averaging, signal generation and test margin. The VF/VT path should be a few seconds.
- ECG front-end, QRS detection and HR averaging must run as a hard-real-time pipeline. Because "inoperable equipment" is a technical alarm and part of essential performance, a watchdog or independent supervisor must detect a stalled pipeline and alarm.
- Battery depletion and power interruption are essential performance, so a low-battery technical alarm and a controlled shutdown path are required.

### Gaps
- Could not retrieve body-clause numbers. TO VERIFY, from domain knowledge of 2-27:2011:
  - Time to alarm for cardiac standstill (asystole) and for HR limits **≤ 10 s** (208.6.6.2.103).
  - Frequency response: monitoring 0.67–40 Hz; diagnostic option 0.05–150 Hz.
  - Electrode offset tolerance ±300 mV DC.
  - Defib recovery: trace back within 5 s (10 s in older editions?).
  - Pacemaker pulse rejection ±2 to ±700 mV amplitude, 0.1–2 ms width.
  - Tall T-wave rejection up to 1.2 mV (unverified).
  - Lead-off detection timing.
  - Minimum sampling rate. No explicit sampling-rate requirement is known; it is implied by the bandwidth and pacer-detection rules.
- VF time-to-alarm: no explicit VF limit was found. 2-27 tests VT (B1/B2) by disclosure.

## IEC 80601-2-49 (multifunction patient monitors)

### Takeaway
The current text is IEC 80601-2-49:2018 (Ed. 1) + AMD1:2024. It replaced IEC 60601-2-49:2011 and covers professional, EMS and home use. Its alarm requirements were largely moved into IEC 60601-1-8. No clause text on single-function failure or separated/remote displays could be retrieved.

### Cited Findings
- First edition 2018, which cancels and replaces IEC 60601-2-49:2011. Scope: multifunction monitors in professional facilities, EMS and home environments — [IEC webstore](https://webstore.iec.ch/publication/30552)
- Amended by AMD1:2024. A consolidated "2018+AMD1:2024 CSV" is sold — [AFNOR boutique](https://www.boutique.afnor.org/en-gb/standard/iec-806012492018-amd12024-csv/medical-electrical-equipment-part-249-particular-requirements-for-the-basic/xs300674/431445)
- Scope as described by one seller: equipment for a single patient with two or more physiological monitoring units. The major changes are in Clause 208, because many former requirements are now covered by 60601-1-8 — [search summary of SIS/genorma listings](https://www.sis.se/en/produkter/health-care-technology/medical-equipment/diagnostic-equipment/iec-80601-2-492018)

### Inferences
- Each parameter function also falls under its own particular standard (2-27, 2-30, 2-61, 2-56, 2-55). Isolating faults per function (separate processes or partitions per parameter, so one failure cannot silence another) is the defensible architecture under 60601-1 essential performance and risk management.

### Gaps
- The 2-49 clauses on (a) failure of one monitoring function not affecting others, (b) separated/remote displays and their latency, and (c) the AMD1:2024 changes were not retrieved (paywalled). TO VERIFY: 2-49 is believed to require that the failure of one physiological function does not affect the others, and that a technical alarm is raised.
- FDA recognition of 80601-2-49:2018 (+A1:2024) was not confirmed.

## ISO 80601-2-61 (pulse oximeters)

### Takeaway
The **3rd edition, ISO 80601-2-61:2026**, replaced the 2017 edition. It aligns with 60601-1-8+A2:2020, tightens accuracy (lower maximum Arms) and increases skin-pigmentation diversity in clinical studies. It defines a "data update period", separate from display refresh, which is typically about 1 s. The numeric limits in clauses 4.101/4.102 were not retrieved.

### Cited Findings
- ISO 80601-2-61:2026 (third edition) cancels and replaces the 2017 edition. Main changes:
  - alignment with 60601-1:2005+A1+A2:2020, 60601-1-8:2006+A1+A2:2020, 60601-1-2:2014+A1:2020 and 60601-1-6 + A2:2020;
  - increased disclosure;
  - more, and more diverse, clinical-study participants;
  - **reduced maximum permissible Arms**;
  - required differential bias determination;
  - accessories included in clinical verification;
  - ISO 20417 harmonization.
  - Source: [ISO 80601-2-61:2026 sample](https://cdn.standards.iteh.ai/samples/iso/iso-80601-2-61-2026/c0eac21c3ef44bdfac21de0071b7ca49/iso-80601-2-61-2026.pdf)
- 201.3.212 **data update period** = "interval in which the pulse oximeter equipment algorithm provides new valid data to the display or the functional connection". Note: this is not the display refresh, which is "typically on the order of 1 s" — [2026 sample](https://cdn.standards.iteh.ai/samples/iso/iso-80601-2-61-2026/c0eac21c3ef44bdfac21de0071b7ca49/iso-80601-2-61-2026.pdf)
- New clauses 201.101 (probes/extenders), 201.102 (saturation pulse information signal) and 201.103 (functional connection) — [2026 sample](https://cdn.standards.iteh.ai/samples/iso/iso-80601-2-61-2026/c0eac21c3ef44bdfac21de0071b7ca49/iso-80601-2-61-2026.pdf)
- The 2017 edition has the clauses "4.101 DATA UPDATE PERIOD" and "4.102 Signal inadequacy" (numbering as given in the DIN TOC) — [DIN TOC](https://www.din.de/de/mitwirken/normenausschuesse/nagesutech/veroeffentlichungen/wdc-beuth:din21:284007657/toc-2811036/download)
- Industry has asked FDA to align its pulse-oximeter guidance with the new ISO edition — [RAPS](https://www.raps.org/resource/stakeholders-fda-should-align-pulse-oximeter-guida.html); [Element white paper](https://www.element.com/resources/white-papers/navigating-iso-80601-2-61-2026-changes-pulse-oximeter-validation)
- Product practice, Philips IntelliVue example configuration:
  - SpO2 high/low alarm delay 10 s, desat delay 20 s.
  - "Smart Alarm Delay" up to a 100 s maximum (510(k) K120366).
  - Source: [IntelliVue MP2-90 configuration manual](https://ia601901.us.archive.org/20/items/manual_Philips_IntelliVue_MP2-90_Patient_Monitor_-_Configuration_manual/Philips_IntelliVue_MP2-90_Patient_Monitor_-_Configuration_manual.pdf); [K120366](https://510k.innolitics.com/device/K120366)

### Inferences
- SpO2 alarm delays of 10–20 s plus averaging exceed the 1-8 10 s disclosure threshold, so the monitor must disclose delay statistics for SpO2. The architecture needs to measure these latencies, not just bound them.

### Gaps
- Not retrieved: numeric data-update-period limits and signal-inadequacy timing. TO VERIFY: the 2017 edition requires a technical alarm or indication if the data update period exceeds **30 s**, and the IFU must disclose alarm delays and averaging.
- FDA recognition of the 2026 edition was not confirmed. The 2017 edition is believed to be recognized; unverified.

## IEC 80601-2-30 (automated NIBP)

### Takeaway
The current text is IEC 80601-2-30:2018 (Ed. 2). Neonatal mode limits pressure to **150 mmHg**. The standard has explicit figures for "cuff pressure and maximum inflation time, NORMAL CONDITION and single fault condition", so overpressure and overtime protection must also hold under single fault. In practice that means a protective means independent of the primary control. Typical compliant devices: maximum cuff pressure 300 mmHg adult/paediatric and 150 mmHg neonatal; maximum measurement time 180 s and 90 s.

### Cited Findings
- 2018 edition. Figure 201.103 = "CUFF pressure and maximum inflation time, NORMAL CONDITION and …" single fault condition. Note to the NEONATAL MODE definition: "used to limit the maximum pressure to 150 mmHg". Table 201.101 lists distributed essential performance requirements — [IEC 80601-2-30:2018 sample](https://cdn.standards.iteh.ai/samples/23259/fce40316b9924647928404a1b28fad3b/IEC-80601-2-30-2018.pdf)
- AMD1:2013 (to the 2009 edition) made the maximum-inflating-time limit (201.104) apply "in any automatic cycling mode" — [IEC 80601-2-30:2009/AMD1:2013 sample](https://cdn.standards.iteh.ai/samples/18470/79326c5d4e954d1b843226ee59b5e89c/IEC-80601-2-30-2009-AMD1-2013.pdf) (via search summary)
- Philips IntelliVue datasheet (complies with 80601-2-30:2010+A1:2013): maximum cuff pressure **300 mmHg** adult/pedi and **150 mmHg** neonatal; maximum measurement time **180 s** adult/pedi and **90 s** neonatal. These are manufacturer specifications, not the clause text — [Philips IntelliVue datasheet](https://www.documents.philips.com/assets/20200401/25414693f74c4a16855aab9000db51f2.pdf)
- A test-equipment vendor describes a neonatal-mode single-fault check with a 30 s threshold. The context is unclear and unverified — [WhaleTeq BPA700 app note](https://www.whaleteq.com/en/app/view32-how-to-use-the-standard-assistant-software-in-bpa700-to-conduct-performance-and-standard-tests-required-in-iec80601-2-30)

### Inferences
- Because the limits apply in single fault condition, a software-only overpressure check on the same processor that drives the pump is insufficient. A hardware pressure switch or comparator with its own valve dump, or an independent supervisory MCU, is the usual design. The real-time software deadline (stop inflation and vent) is set by the pump fill rate against the margin to the limit, so it is likely in the tens of ms. This is derived, not sourced.

### Gaps
- Not retrieved: the exact single-fault pressure ceilings and release times. TO VERIFY:
  - Adult single-fault ceiling 330 mmHg; neonatal 165 mmHg.
  - Pressure must fall below 15 mmHg (neonatal 5 mmHg) within a time limit.
  - Long-term automatic mode: residual pressure < 15/5 mmHg for at least 30 s / 5 s between cycles (unverified).
  - STAT/short-term mode limited to 15 min.
  - Maximum inflation times 180 s / 90 s as clause values.

## ISO 80601-2-56 (thermometers) and respiration/apnea (2-27 impedance respiration, ISO 80601-2-55 capnography)

### Takeaway
No primary source was retrieved in this session. The only sourced apnea timing is secondary commentary ("apnea commonly ~20 s").

### Cited Findings
- Commentary on 60601-1-8 cl. 6.4: apnea delay commonly about 20 s, VF about 4–5 s — [Har-El cl. 6.4](https://standards.har-el.com/Projects/181701/60601-1-8/html/6-4-Delays.htm)

### Inferences
- An apnea alarm with an operator-set delay of 10–60 s will usually exceed the 10 s threshold and needs disclosure under 1-8 6.4.1.

### Gaps
- Not retrieved: ISO 80601-2-55:2018 (respiratory gas monitors) apnea and rise-time / total-system-response-time disclosure, and ISO 80601-2-56:2017(+A1:2018) thermometer time-to-reading disclosure. TO VERIFY: 2-55 requires disclosure of the total system response time (and possibly a technical alarm on occlusion); 2-56 requires disclosure of transient response time for continuous-mode thermometers. Neither is believed to impose a hard apnea deadline. Impedance respiration is not normatively covered by 2-27 for accuracy (unverified).

## IEC 60601-1 general: single fault, essential performance, PEMS (clause 14), applied parts, MOPP

### Takeaway
Only indirect evidence was retrieved. The particular standards make power interruption, battery depletion and "inoperable equipment" technical alarms part of essential performance. 2-27 mandates CF and defibrillation-proof parts, and 2-30 demands safe pressure and time limits under single fault condition. Together these drive hardware-independent protections and supervised software.

### Cited Findings
- The current general standard referenced by 2026 particulars is IEC 60601-1:2005+AMD1:2012+AMD2:2020 — [ISO 80601-2-61:2026 sample](https://cdn.standards.iteh.ai/samples/iso/iso-80601-2-61-2026/c0eac21c3ef44bdfac21de0071b7ca49/iso-80601-2-61-2026.pdf)
- ECG: TYPE CF plus DEFIBRILLATION-PROOF applied parts, and CONTINUOUS OPERATION (2-27 201.6.2, 201.6.6) — [2-27 sample](https://cdn.standards.iteh.ai/samples/16373/0f7df6b93c8c4364b64fda2df084737d/IEC-60601-2-27-2011.pdf)
- Each particular standard has its own clause 201.14 (PEMS), modifying general clause 14 — [2-27 TOC](https://cdn.standards.iteh.ai/samples/16373/0f7df6b93c8c4364b64fda2df084737d/IEC-60601-2-27-2011.pdf); [2-61:2026 TOC](https://cdn.standards.iteh.ai/samples/iso/iso-80601-2-61-2026/c0eac21c3ef44bdfac21de0071b7ca49/iso-80601-2-61-2026.pdf)

### Inferences
- Essential performance has to be maintained in single fault condition. For alarms, the common reading is that a single fault must not cause silent loss of monitoring: it must either keep working or raise a technical alarm. This favours an independent watchdog or supervisor and an alarm path (buzzer or LED) that can annunciate equipment failure even if the main CPU or OS hangs. This is derived, not quoted.

### Gaps
- Not retrieved: general-standard clause text on single fault condition (4.7), essential performance (4.3), PEMS clause 14 (14.1–14.13 PEMS development life cycle, which points to IEC 62304), MOPP and insulation values (2 MOPP for patient isolation: 4 kV AC test, 8 mm creepage at 250 V — TO VERIFY), CF leakage limits (TO VERIFY: 10 µA NC / 50 µA SFC patient leakage), and FDA recognition numbers for 60601-1 Ed 3.2 and the particulars.
