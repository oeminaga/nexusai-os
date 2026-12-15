# Regulation and Clinical Evidence for AI-Generated Alerts in ICU Patient Monitoring

Research date: 2026-11-17. Tags: **[FINAL]**, **[DRAFT]**, **[DISCUSSION]** (not guidance), **[BK]** = from the researcher's background knowledge, and its primary URL was not re-fetched this session, so verify it before citing in regulatory submissions. Many 2026 facts come from secondary commentary (law firms, vendors, CRS), as noted in each case. Search budget was about 17 tool calls, so several predicates remain unverified (see Gaps).

## 1. FDA Clinical Decision Support (CDS) Software guidance: why alarms and monitoring are excluded from Non-Device CDS

### Takeaway
An AI alert on a bedside monitor fails the Non-Device CDS carve-out in two ways. It fails Criterion 1 because it analyzes "a pattern or signal from a signal acquisition system". It fails Criterion 3/4 because it is time-critical, and the 2026 guidance still lists alerting HCPs to "possible patient deterioration" as a device function. Any monitor AI alert function is therefore a regulated device function. The January 2026 revision moved the time-critical logic and did not soften it for alarms.

### Cited Findings
- **Statutory basis [BK]:** Non-Device CDS is defined by FD&C Act §520(o)(1)(E), which the 21st Century Cures Act (2016) added. FDA's interpretive guidance was finalized on 28 Sep 2022 (docket FDA-2017-D-6569) — [FDA CDS guidance page](https://www.fda.gov/regulatory-information/search-fda-guidance-documents/clinical-decision-support-software)
- **January 2026 revision [FINAL]:** FDA issued revised final CDS guidance (and General Wellness guidance) on 6 Jan 2026 with no draft-and-comment stage. It re-issued the CDS guidance on 29 Jan 2026 with "a minor correction deleting a reference to time-critical decision-making on pages 13–14" — [JD Supra / NatLawReview summary](https://natlawreview.com/article/ringing-new-year-digital-health-fda-updates-guidance-documents-clinical-decision); [Ropes & Gray](https://www.ropesgray.com/en/insights/alerts/2026/01/fda-adapts-with-the-times-on-digital-health-updated-guidances-on-general-wellness-products); [IntuitionLabs](https://intuitionlabs.ai/articles/fda-digital-health-technology-guidance-requirements)
- **The four criteria (2026 wording, paraphrased).** Software is Non-Device CDS only if it meets all four:
  - (1) It does not acquire, process or analyze a medical image, a signal from an IVD, or "a pattern or signal from a signal acquisition system".
  - (2) It displays, analyzes or prints medical information.
  - (3) It supports or provides recommendations to an HCP.
  - (4) It enables the HCP "to independently review the basis" so the HCP does not rely primarily on the output.
  - Source: [Hardian Health](https://www.hardianhealth.com/insights/fda-2026-clinical-decision-support-c-guidance-update)
- **Criterion 1 and monitor AI:** Continuous ECG, SpO2 pleth, arterial-line waveforms and other physiological waveforms from the monitor's acquisition front end are "patterns or signals from a signal acquisition system". Software that analyzes them fails Criterion 1 outright and is a device function, whatever its output format — [Hardian Health](https://www.hardianhealth.com/insights/fda-2026-clinical-decision-support-c-guidance-update)
- **Time-critical, 2022 vs 2026:** The 2022 guidance read Criterion 3 to exclude software "intended to support time-critical decision-making". The 2026 version removed that explicit point. Commentators read the concept as now sitting under Criterion 4, which is "unlikely to be met in time-critical scenarios". Hardian argues "FDA's stance is unchanged" — [Hardian Health](https://www.hardianhealth.com/insights/fda-2026-clinical-decision-support-c-guidance-update). Other commentary notes that at least one passage still says time-critical software does not meet Criterion 3, and that "time-critical" is not defined — [Clint Johnson analysis](https://www.clint-johnson.com/articles/fda-2026-cds-guidance-generative-ai); [EvidenceMD](https://evidencemd.ai/blogs/fda-clinical-decision-support-guidance)
- **Alarms and deterioration examples:** The 2026 guidance still lists, as device software, tools that detect possible stroke, sepsis or MI, or "provide an alarm or alert to HCPs of possible patient deterioration". Another listed example is a function that "predicts risk of a cardiovascular event in the next 24 hours" — [search synthesis of NatLawReview/Hardian](https://natlawreview.com/article/ringing-new-year-digital-health-fda-updates-guidance-documents-clinical-decision); [Hardian Health](https://www.hardianhealth.com/insights/fda-2026-clinical-decision-support-c-guidance-update)
- **Single recommendations:** Under the new Criterion 3 enforcement discretion, a single-option output is acceptable only "if only one option was clinically appropriate". This applies to CDS used by HCPs only. Patient-facing tools fall under other policies — [Hardian Health](https://www.hardianhealth.com/insights/fda-2026-clinical-decision-support-c-guidance-update)
- **LLMs and the 2026 text:** The 2026 CDS guidance text never mentions generative AI or LLMs — [Clint Johnson](https://www.clint-johnson.com/articles/fda-2026-cds-guidance-generative-ai)

### Inferences
- For NexusAI, any on-device AI output that is computed from monitor signals and presented as an alert (NPU waveform models, or an LLM summarizing trends into a warning) is device software. It cannot be positioned as Non-Device CDS.
- An LLM that only summarizes EHR-type text (for example a discharge note), sits outside the alarm path and is not time-critical might, in principle, meet the criteria. On a bedside monitor that ingests waveforms, the separation would need to be architectural and demonstrable.
- "Independent review of the basis" (Criterion 4) is a useful design principle even when the device is regulated. Show the contributing vitals and trends behind every AI alert.

### Gaps
- The verbatim 2026 guidance text (pages 13–14 after the correction) was not fetched this session. Exact quotes should be pulled from the FDA PDF.

## 2. FDA AI-specific framework: AI-enabled DSF draft guidance (Jan 2025), PCCP final guidance, GMLP, and the stance on LLMs and generative AI

### Takeaway
As of late 2026 the January 2025 AI-enabled device lifecycle guidance is still a **draft**, although it is on CDRH's FY2026 "A-list" for finalization. The PCCP guidance for AI-enabled devices is **final** (Dec 2024, updated version dated Aug 2025). GMLP is a set of 10 guiding principles (2021). For generative AI, FDA has issued only a **discussion paper** (Aug 2026). The CRS reports that no generative-AI device appears to have been authorized yet. An on-device LLM that raises alerts would therefore be a first-of-kind submission.

### Cited Findings
- **Lifecycle draft:** "Artificial Intelligence-Enabled Device Software Functions: Lifecycle Management and Marketing Submission Recommendations" (docket FDA-2024-D-4488, issued 7 Jan 2025) is still marked draft or "Not for implementation". It is on CDRH's FY2026 final-guidance agenda but had not been finalized as of early Aug 2026 — [IntuitionLabs](https://intuitionlabs.ai/articles/fda-ai-ml-samd-guidance-compliance); [FDA AI-enabled devices page](https://www.fda.gov/medical-devices/digital-health-center-excellence/artificial-intelligence-enabled-medical-devices). No source found reported it as finalized by Nov 2026.
- **PCCP:** "Marketing Submission Recommendations for a Predetermined Change Control Plan for Artificial Intelligence-Enabled Device Software Functions" was finalized in Dec 2024. The current version is dated Aug 2025 — [IntuitionLabs](https://intuitionlabs.ai/articles/fda-ai-ml-samd-guidance-compliance); [FDA PDF](https://www.fda.gov/media/166704/download). [BK] A PCCP has three parts: a Description of Modifications, a Modification Protocol, and an Impact Assessment. Statutory authority is FD&C Act §515C, added by FDORA (Dec 2022).
- **GMLP [BK]:** The 10 Good Machine Learning Practice guiding principles were published jointly by FDA, Health Canada and MHRA in Oct 2021. They include multidisciplinary expertise, representative datasets, independence of training and test sets, a focus on human-AI team performance, and deployed-model monitoring. Companion transparency principles followed in 2024, and PCCP guiding principles followed in Oct 2023 — [FDA GMLP page](https://www.fda.gov/medical-devices/software-medical-device-samd/good-machine-learning-practice-medical-device-development-guiding-principles)
- **Cybersecurity:** FDA issued a cybersecurity final guidance on 3 Feb 2026 — [IntuitionLabs](https://intuitionlabs.ai/articles/fda-digital-health-technology-guidance-requirements)
- **Digital Health Advisory Committee (DHAC) meetings:** DHAC met on 20–21 Nov 2024 on "Total Product Lifecycle Considerations for Generative AI-Enabled Devices". It met again on 6 Nov 2025 on generative-AI digital mental health devices. No 2026 DHAC meeting was found — [search synthesis; FDA meeting materials](https://www.fda.gov/media/189392/download)
- **Generative AI discussion paper [DISCUSSION]:** On 18 Aug 2026 CDRH's Digital Health Center of Excellence released "Considerations for the Regulation of Generative AI-Enabled Medical Devices" (docket FDA-2026-N-7874). Comments closed 19 Oct 2026. It is explicitly not draft or final guidance. Commentators report that it:
  - proposes a two-axis risk framework;
  - suggests a clinician-panel consensus comparator for open-ended outputs;
  - says an LLM could act as an adjudicator for benchmarking if independence criteria are met.
  - Sources: [Innolitics](https://innolitics.com/articles/fda-generative-ai-medical-devices-discussion-paper/); [Maynard Nexsen](https://www.maynardnexsen.com/publication-fda-releases-discussion-paper-on-generative-ai-enabled-medical-devices-what-manufacturers-and-investors-need-to-know); [public comment example](https://downloads.regulations.gov/FDA-2026-N-7874-0113/attachment_1.pdf)
- **No authorized genAI device yet:** The CRS (In Focus IF13245, Jun 2026) says the agency "does not appear to have authorized for marketing any generative AI (genAI)-enabled device". In Mar 2026 FDA granted Breakthrough designation to a patient-facing clinical genAI application from RecovryAI — [CRS IF13245](https://www.congress.gov/crs-product/IF13245) (page returned 403 when fetched; content via search snippet); [CRS PDF](https://www.congress.gov/crs_external_products/IF/PDF/IF13245/IF13245.1.pdf)
- **Earlier FDA commentary [BK]:** FDA leadership (Warraich, Tazbaz and Califf, JAMA, Oct 2024) argued that LLMs need lifecycle, post-market and local performance monitoring. This came before the DHAC meeting.

### Inferences
- A practical strategy is to keep the LLM out of the alarm-generating path. NPU models with fixed, locked weights and characterized performance would generate alerts, with a PCCP covering planned retraining. The LLM would be limited to explanation or summarization of an alert that a validated model already produced. An LLM in the alert-decision path would have no predicate and no final guidance.
- A PCCP is the mechanism for any planned model updates delivered through NexusAI's OTA A/B path. Updates outside the PCCP need a new submission.

### Gaps
- Whether the Jan 2025 lifecycle draft was finalized between Aug and Nov 2026 is unconfirmed. Check the FDA guidance database.
- The DHAC Nov 2024 executive summary and its specific recommendations (for example on hallucination metrics and post-market monitoring) were not fetched.

## 3. Cleared predicates for AI and algorithmic deterioration alerts

### Takeaway
The main regulatory "home" for ML deterioration-likelihood indices is **21 CFR 870.2210, Adjunctive Predictive Cardiovascular Indicator** (Class II, special controls). It was created by the Edwards Acumen HPI De Novo (**DEN160044**, not DEN190005, product code QAQ, Mar 2018). CLEW ICU (QNL) used it via 510(k). General early warning scores (Rothman Index, eCART) were cleared by 510(k). Prenosis Sepsis ImmunoScore was a De Novo (2024). All found predicates **add** an adjunctive score or alert. None found is labeled to replace, modify or suppress standard physiological alarms. Labeling uses "adjunctive" language, for example "no therapeutic decisions should be made based solely on" the index.

### Cited Findings
- **Edwards Acumen Hypotension Prediction Index (HPI):**
  - De Novo **DEN160044**: received 26 Sep 2016, granted 16 Mar 2018.
  - Class II with special controls; new regulation 21 CFR 870.2210 (adjunctive predictive cardiovascular indicator); product code **QAQ**.
  - Indicated for OR patients on advanced hemodynamic monitoring. Predicts hypotension, defined as MAP < 65 mmHg for at least 1 minute.
  - Labeling: "no therapeutic decisions should be made based solely on the HPI". Rx only.
  - Later 510(k) K183646 extended it to the EV1000 and HemoSphere platforms.
  - Sources: [Innolitics DEN160044](https://fda.innolitics.com/device/DEN160044); [FDA decision summary (archived)](https://public4.pagefreezer.com:443/content/FDA/01-03-2022T00:42/https://www.accessdata.fda.gov/cdrh_docs/pdf16/DEN160044.pdf); [FDAnews](https://fdanews.com/articles/186051-edwards-lifesciences-granted-de-novo-request-for-acumen-hpi-software)
  - The task's number "DEN190005" could not be matched to HPI.
- **CLEWICU System (CLEW Medical):**
  - **K200717**, decision letter dated 6 Jan 2021 (cleared 9 Jan 2021 per Innolitics).
  - 21 CFR 870.2210, Class II, product code **QNL**.
  - Indication: "physiological insight into a patient's likelihood of future hemodynamic instability" in ICU patients aged 18 and over.
  - The CLEWHI model predicts instability requiring vasopressor or inotrope support. CLEWLR flags low-risk patients.
  - Reported CLEWHI sensitivity was 60.6% and PPV 22.3%, against acceptance targets of ≥56.9% and ≥20.7%.
  - Follow-on clearance K233216 (Jan 2024) covers hospital critical care settings. K212219 (AHI System) lists QNL and K200717 as a secondary predicate.
  - Sources: [FDA K200717 PDF (archived)](https://public4.pagefreezer.com:443/content/FDA/25-10-2022T09:17/https://www.accessdata.fda.gov/cdrh_docs/pdf20/K200717.pdf); [Innolitics K200717](https://510k.innolitics.com/device/K200717); [FDA K212219](https://www.accessdata.fda.gov/cdrh_docs/pdf21/K212219.pdf)
  - The roughly 22% PPV means most CLEWHI alerts would not be followed by the event. This is directly relevant to fatigue (Section 5).
- **PeraHealth Rothman Index (PeraServer):**
  - 510(k) **K172959**, cleared May 2018.
  - Indicated "wherever there is interest in generating Rothman Index (RI) scores"; validated for neonatal, pediatric and adult patients.
  - PeraHealth was acquired by Spacelabs in Feb 2023.
  - Sources: [FDA K172959](https://www.accessdata.fda.gov/cdrh_docs/pdf17/K172959.pdf); [pharmaphorum](https://pharmaphorum.com/news/fda-clears-perahealths-lifesaving-clinical-surveillance-tech); [Spacelabs](https://spacelabshealthcare.com/2023/02/15/spacelabs-healthcare-expands-clinical-informatics-capabilities-with-acquisition-of-predictive-analytics-company-perahealth/)
- **eCARTv5 (AgileMD):**
  - 510(k) **K233253**, announced 25 Jun 2024.
  - For hospitalized adults on **ward** units (not the ICU); risk of death or ICU transfer.
  - Built on nearly 2 million hospitalizations across 21 hospitals.
  - Registry-reported AUROC: 0.834 for 24-hour deterioration, and 0.895 in a second multicenter study.
  - Sources: [BusinessWire](https://www.businesswire.com/news/home/20240625599976/en); [CHAI registry](https://registry.chai.org/agilemd/ecartv5)
- **Only two cleared general EWS:** "only 2 general early warning scores have been cleared by the FDA to date, the Rothman Index and eCARTv5" (JAMA Netw Open, 2024) — [JAMA Netw Open](https://jamanetwork.com/journals/jamanetworkopen/fullarticle/2824885)
- **Prenosis Sepsis ImmunoScore:**
  - De Novo **DEN230036**, decision 2 Apr 2024; first AI sepsis diagnostic authorized.
  - Predicts sepsis presence or progression within 24 hours from up to 22 inputs, including biomarkers.
  - External AUROC 0.81 (95% CI 0.77–0.86, n=698). Published in NEJM AI, 27 Nov 2024.
  - Sources: [Innolitics DEN230036](https://fda.innolitics.com/search/DEN230036); [medRxiv validation](https://medrxiv.org/content/10.1101/2024.05.06.24306954v2)
- **Epic Sepsis Model (non-device controversy) [BK]:**
  - Wong et al., JAMA Intern Med 2021 (doi:10.1001/jamainternmed.2021.2626), 27,697 patients at Michigan Medicine.
  - External AUROC 0.63, against a vendor-reported 0.76–0.83.
  - It missed 67% of sepsis cases and alerted on 18% of all hospitalized patients.
  - It was deployed without FDA review as EHR-embedded CDS.
  - The numbers were not re-verified in this session's searches. Confirm from the paper.
- **Masimo ORi and Adaptive Threshold Alarm (ATA):** Rad-97 operator's manuals state that ORi and ATA are "currently not available in the U.S.A. and territories relying on FDA market clearance" — [Masimo Rad-97 manual](https://techdocs.masimo.com/globalassets/techdocs/pdf/lab-9275k_master.pdf); [earlier manual version](https://techdocs.masimo.com/globalassets/techdocs/pdf/lab-9275d_master.pdf)

### Inferences
- **The closest predicate for a monitor-embedded ML instability index is 870.2210 (QAQ/QNL) via 510(k).** For a sepsis-type output, DEN230036 is the predicate. A ward EWS has K172959 or K233253 as predicates. Each predicate's special controls (per the HPI De Novo) would include clinical performance testing, software V&V and adjunctive labeling.
- Every predicate found *adds* an indicator. None changes the underlying monitor's standard alarms. Keep standard IEC 60601-1-8 / IEC 80601-2-49 physiological alarms independent of the AI layer, and treat AI alerts as a separate, lower-priority, adjunctive channel.

### Gaps
- Philips IntelliVue Guardian / EWS (IntelliVue Guardian Solution), Masimo Halo index, Dascena (InSight, which received Breakthrough designation, clearance unconfirmed), Biofourmis (Biovitals Analytics Engine, 510(k) 2019 [BK]), Current Health, and CONCERN (Columbia, research CDS with no known clearance [BK]) were **not verified** this session. Their product codes, pathways and alarm interaction need direct FDA database lookups.
- The eCART product code was not confirmed.
- No source was found for whether HPI's alert is "alarm-priority" under IEC 60601-1-8.

## 4. Can an FDA-cleared product suppress or delay standard physiological alarms with AI or algorithms?

### Takeaway
Yes, but only via **deterministic, clinician-configurable** alarm-management features built into the pulse oximeter or monitor and cleared as part of that device. Examples are Nellcor SatSeconds (integral of depth × duration below threshold) and configurable alarm delays. No evidence was found of any FDA-cleared product that uses a learned ML model to suppress or delay standard physiological alarms. Masimo's personalized Adaptive Threshold Alarm is not available in the US. Supporting evidence for delays and integrals is mostly retrospective or small prospective NICU studies, and none of it established missed-event safety in the ICU.

### Cited Findings
- **SatSeconds (Nellcor OxiMax N-600x):** A prospective study of 50 infants in 3 NICUs found the feature reduced nuisance alarms. Agreement with nurse-identified desaturation events did not meaningfully improve as settings rose (10, 25, 50, 100 tested). A separate report says alarms fell to 40% at a setting of 50 — [Stefanescu et al., Respir Care 2016](https://pubmed.ncbi.nlm.nih.gov/26508772/)
- **How SatSeconds works:** SatSeconds = percent desaturation below the threshold × duration. It maps to threshold-and-delay pairs, for example 90% with a 10–15 s delay (competitor vendor whitepaper) — [Masimo/GE alarm whitepaper](https://www.masimo.co.uk/siteassets/uk/documents/pdf/clinical-evidence/whitepapers/lab6145a_whitepapers_ge_alarm_management.pdf)
- **Delay and threshold changes in ICU data:** A retrospective analysis of 962 ICU patient records found that lowering SpO2 thresholds and lengthening delays reduced alarm rates. A threshold of 88% with a 25 s delay gave a 62% decrease compared with 90% and 15 s. The study was retrospective and did not prove safety — [Welch et al. / PMC4891882](https://www.ncbi.nlm.nih.gov/pmc/articles/PMC4891882/)
- **Masimo ATA:** It sets a patient-specific baseline and lets shallow desaturations persist longer than deep ones (vendor whitepaper). It is **not available in the US** per Rad-97 manuals — [Masimo ATA whitepaper](https://www.masimo.com/siteassets/uk/documents/pdf/lab6255c_advanced_threshold_alarm_whitepaper.pdf); [Rad-97 manual](https://techdocs.masimo.com/globalassets/techdocs/pdf/lab-9275k_master.pdf)
- **Patents:** Masimo holds patents on "nuisance alarm reductions in a physiological monitor" (US 8,401,606 / 8,401,607) — [USPTO 8401606](https://image-ppubs.uspto.gov/dirsearch-public/print/downloadPdf/8401606)

### Inferences
- Under ISO 14971 and IEC 60601-1-8, delaying or suppressing a standard alarm risks a missed true event, which is a direct path to patient harm. That would likely require clinical data on sensitivity for true events (missed-alarm rate) and not just alarm-rate reduction. It would also push toward a stricter pathway.
- **Design recommendation:** the AI layer must never suppress, delay or downgrade a standard alarm by default. It may add context such as "probable artifact" annotations, but the standard alarm still sounds. Any alarm-delay feature should be deterministic and configured by the clinician or institution within cleared limits, consistent with NPSG.06.01.01 policies on who may change alarm parameters.

### Gaps
- FDA clearance numbers for SatSeconds and for Philips "smart alarm delays" / ST-segment and arrhythmia alarm-delay features were not found.
- No FDA document was found that states a validation standard for alarm suppression.
- Whether any ML-based arrhythmia false-alarm filter (for example GE or Philips "Advanced Event Surveillance", or research filters) has been cleared is unverified.

## 5. Alarm fatigue evidence: rates, false-alarm proportions, Joint Commission, ECRI, and whether ML alerts reduce or add fatigue

### Takeaway
ICU monitors generate enormous alarm volumes that are mostly false or non-actionable. The UCSF study logged 2.56 M alarms in 31 days across 461 patients, and 88.8% of annotated arrhythmia alarms were false. Joint Commission NPSG.06.01.01 makes alarm management an accreditation requirement. ECRI's 2026 hazard list is topped by AI chatbot misuse. ML deterioration alerts have shown mortality associations in observational studies, but modest PPVs mean they can add burden unless they are tiered and actionable.

### Cited Findings
- **UCSF study (Drew et al., PLoS One, 22 Oct 2014, doi:10.1371/journal.pone.0110274):**
  - 461 adults in 5 UCSF ICUs over 31 days; **2,558,760** unique alarms.
  - Arrhythmia alarms were 1,154,201. Of an annotated subset of **12,671** arrhythmia alarms, **88.8%** were false positives. Sources disagree on which denominator carries the 88.8%; the annotated subset is most likely.
  - Causes: inappropriate alarm settings, persistent atrial fibrillation, and non-actionable events such as PVCs and brief ST spikes.
  - Sources: [UCSF news](https://www.ucsf.edu/news/2014/10/119601/hospital-logs-staggering-25-million-alarms-just-month); [UNC summary](https://nursing.unc.edu/news/modern-monitoring-systems-contribute-to-alarm-fatigue-in-hospitals); [eScholarship full text](https://escholarship.org/content/qt4fr9219w/qt4fr9219w.pdf)
- **Joint Commission NPSG.06.01.01 ("Improve the safety of clinical alarm systems"):**
  - Approved 2013 and phased in 2014–2016 for hospitals and critical access hospitals.
  - Elements of performance: leadership makes alarm safety a priority; the organization identifies the most important alarm signals using patient risk and alarm-fatigue criteria; it sets policies on alarm settings, who may disable or change parameters, and monitoring and response; it checks settings and educates staff.
  - It is still present in the Jan 2025 hospital NPSG manual.
  - Sources: [Joint Commission NPSG Jan 2025 (HAP)](https://digitalassets.jointcommission.org/api/public/content/9be383450fc941df806b76c5fbdd9ae6?v=3c600c3a); [TJC R3 Report](https://digitalassets.jointcommission.org/api/public/content/aa15f8d34283484d9947f6802aa14122?v=4e9c34ef)
- **ECRI Top 10 Health Technology Hazards for 2026 (21 Jan 2026):** #1 is misuse of AI chatbots in healthcare. #9 is "technology designs or configurations that prompt unsafe clinical workflows". Alarm hazards per se are not in the 2026 top 10. [BK] Alarm hazards topped ECRI lists repeatedly in the 2010s, for example #1 in 2012–2015 — [ECRI Executive Brief](https://assets.ecri.org/PDF/ECRI_Top_10_Health_Technology_Hazards_for_2026_Executive_Brief.pdf); [ECRI news](https://home.ecri.org/blogs/ecri-news/misuse-of-ai-chatbots-tops-annual-list-of-health-technology-hazards)
- **AAMI:** AAMI work on "Right Alert, Right Time: Developing Clinically Meaningful, Actionable Alarm Notifications" (BI&T) emphasizes actionability as the design target — [AAMI Array](https://array.aami.org/doi/full/10.2345/0899-8205-54.1.12)
- **Advance Alert Monitor (Escobar et al., NEJM 2020):** The ML deterioration alert targeted non-ICU adults and used remote nurses as a buffer. 30-day mortality after an alert was lower, with adjusted RR 0.84 (95% CI 0.78–0.90). The design was observational and staggered — [PMC7787261](https://pmc.ncbi.nlm.nih.gov/articles/PMC7787261)
- **TREWS (Adams et al., Nat Med 2022, doi:10.1038/s41591-022-01894-0):**
  - Prospective study at 5 sites with 6,877 sepsis patients.
  - Alert confirmation within 3 h was associated with an adjusted mortality difference of −3.3% (CI −5.1 to −1.7), and median antibiotic timing was 1.85 h faster.
  - A companion paper (Henry et al., Nat Med 2022) studied adoption and provider confirmation behavior.
  - Sources: [PMC9512693](https://pmc.ncbi.nlm.nih.gov/articles/PMC9512693); [Henry et al. Nat Med](https://www.nature.com/articles/s41591-022-01895-z)
- **ML alerts can add burden:** The CLEWHI clearance reported a PPV of about 22% — [FDA K200717](https://public4.pagefreezer.com:443/content/FDA/25-10-2022T09:17/https://www.accessdata.fda.gov/cdrh_docs/pdf20/K200717.pdf). [BK] The Epic Sepsis Model alerted on 18% of hospitalized patients (Wong 2021). Low-PPV alerts compound alarm fatigue.

### Inferences
- The benefit seen in AAM and TREWS came with **human-in-the-loop workflows**: a remote nurse buffer (AAM) and clinician confirmation (TREWS). The evidence supports AI alerts that are tiered, routed to a review step, and actionable, not new audible bedside alarms.
- For NexusAI, AI alerts should default to a non-audible advisory or information tier with an explicit basis display. Alert rate per patient-day and PPV should be measured and reported as acceptance criteria (as the CLEWICU submission did). AI alerts should be included in the institution's NPSG.06.01.01 alarm inventory.

### Gaps
- No high-quality RCT was found that shows ML alerts *reduce* overall alarm burden at the bedside in the ICU.
- No 2026-specific alarm-rate meta-analysis was retrieved.
- Whether the 2026 Joint Commission manual changed NPSG.06.01.01 is unconfirmed.

## 6. EU: MDR Rule 11, the AI Act high-risk timeline, and their interaction

### Takeaway
Under MDR Annex VIII Rule 11, monitoring software is class IIa by default and **class IIb** when it monitors vital physiological parameters whose variation could cause immediate danger. ICU vital-sign AI alerts are therefore at least IIb and require notified-body involvement. AI in an MDR device that needs a notified body is high-risk under AI Act Art. 6(1)/Annex I. The Digital Omnibus (Regulation (EU) 2026/1744, in force 27 Jul 2026 per secondary sources) moved that application date from **2 Aug 2027 to 2 Aug 2028**.

### Cited Findings
- **Rule 11 tiers:** Software for monitoring physiological processes is IIa. It is **IIb** if it monitors vital physiological parameters where variations could result in immediate danger. Software that informs decisions is IIa, IIb if the decision could cause serious deterioration, and III if it could cause death or irreversible deterioration — [Johner Institute](https://www.johner-institute.com/articles/regulatory-affairs/mdr-rule-11-software/); [Bristows on MDCG 2019-11](https://www.bristows.com/news/deciphering-rule-11-new-guidance-on-the-classification-of-software-medical-devices-under-the-eu-mdr)
- **MDCG 2019-11 vital-parameter examples:** respiration, heart rate, cerebral functions, blood gases, blood pressure and body temperature. The guidance was revised in 2025 (Rev.1). It is non-binding — [OpenRegulatory MDCG 2019-11](https://openregulatory.com/mdcg/mdcg-2019-11); [CASRAI](https://casrai.org/guides/eu-mdr-rule-11)
- **AI Act and Digital Omnibus:** Annex I (product-legislation) high-risk obligations moved from 2 Aug 2027 to **2 Aug 2028**, and Annex III stand-alone systems moved to 2 Dec 2027. The provisional deal was reached around 6–7 May 2026 and entered into force 27 Jul 2026, cited as Regulation (EU) 2026/1744. These are secondary sources, so verify in the Official Journal — [Legalithm tracker](https://www.legalithm.com/en/blog/ai-act-medical-devices-deadlines-omnibus-tracker); [Specculo](https://specculo.com/eu-ai-act-omnibus-hrai-delay-medical-devices/); [ObsidianRI](https://obsidianri.com/blog/newsroom-eu-20260713-ai-act-medical-device-deadlines); [SIG summary](https://www.softwareimprovementgroup.com/blog/eu-ai-act-summary/)
- **Obligations unchanged:** The delay does not change what is high-risk, only when obligations apply — [ObsidianRI](https://obsidianri.com/blog/newsroom-eu-20260713-ai-act-medical-device-deadlines)
- **Open MDR 2.0 question:** It is unresolved whether the MDR revision would move devices from Annex I Section A to Section B, which would change how the AI Act applies — [Legalithm](https://www.legalithm.com/en/blog/ai-act-medical-devices-deadlines-omnibus-tracker)
- **Interaction mechanics [BK]:**
  - AI Act Art. 43(3) integrates the high-risk conformity assessment into the MDR notified-body procedure.
  - Art. 8(2) allows the technical documentation to be combined.
  - MDCG 2025-6 / AIB 2025-1 (Jun 2025) is the joint FAQ on MDR/IVDR and AI Act interplay.
  - Obligations include risk management (Art. 9), data governance (Art. 10), logging (Art. 12), transparency (Art. 13), human oversight (Art. 14), and accuracy, robustness and cybersecurity (Art. 15).
  - Source: [Regulation (EU) 2024/1689 on EUR-Lex](https://eur-lex.europa.eu/eli/reg/2024/1689/oj)
- **General-purpose AI [BK]:** GPAI-model obligations (Art. 53) have applied since 2 Aug 2025. They fall on the *model provider*. A device manufacturer integrating an open-weight LLM would be the provider of the high-risk *system*.

### Inferences
- An ICU monitor AI alert is MDR IIb, and is also AI Act high-risk from 2 Aug 2028. Art. 12 automatic logging and Art. 14 human oversight map naturally onto NexusAI's existing hash-chained audit log and its "adjunctive, never suppress" alert design.
- Art. 14 human oversight supports keeping the clinician in control of any change to alarm behavior (see Section 4).

### Gaps
- The Official Journal text of Regulation (EU) 2026/1744 was not fetched. The number and dates are from secondary commentary.
- The MDCG 2025-6 / AIB 2025-1 FAQ contents were not verified this session.
