# BUSINESS ASSOCIATE AGREEMENT (BAA)
**Medical Device Security Stack Service**

---

## BUSINESS ASSOCIATE AGREEMENT

This Business Associate Agreement (this "**Agreement**") is entered into as of **[DATE]** ("**Effective Date**"), between:

**[COVERED ENTITY NAME]**, a [TYPE OF ENTITY] ("**Covered Entity**"), and

**NexusAI OS Medical Device Security Stack** represented by **[SERVICE PROVIDER LEGAL ENTITY]** ("**Business Associate**").

---

## RECITALS

**WHEREAS**, Covered Entity is a [DESCRIPTION: hospital, clinic, healthcare provider] and covered entity regulated under the Health Insurance Portability and Accountability Act of 1996, 42 U.S.C. § 1301 et seq. (the "**Act**") and the Privacy, Security, and Breach Notification Rules issued thereunder ("**HIPAA Rules**");

**WHEREAS**, Business Associate provides medical device software services including security, image processing, and webhook delivery ("**Services**");

**WHEREAS**, in the course of providing Services, Business Associate will create, receive, maintain, or transmit Protected Health Information (PHI, as defined below) on behalf of Covered Entity;

**WHEREAS**, Business Associate and Covered Entity desire to comply with the Privacy, Security, and Breach Notification Rules;

**NOW, THEREFORE**, in consideration of the mutual covenants and premises contained herein, and for other good and valuable consideration, Business Associate and Covered Entity agree as follows:

---

## 1. DEFINITIONS

1.1 **"Breach"** has the same meaning as the term "Breach of unsecured PHI" in 45 CFR §164.400 et seq.

1.2 **"Breach Notification Rule"** means 45 CFR §§164.400-414.

1.3 **"Business Associate"** means NexusAI OS Medical Device Security Stack software and systems, operated by [SERVICE PROVIDER].

1.4 **"Covered Entity"** means [HOSPITAL/PROVIDER NAME] and any affiliated covered entities.

1.5 **"Electronic Health Information (EHI)"** means PHI that is stored or transmitted in electronic form.

1.6 **"HIPAA Rules"** means the Privacy Rule (45 CFR §§164.100-534), the Security Rule (45 CFR §§164.200-318), and the Breach Notification Rule (45 CFR §§164.400-414).

1.7 **"Protected Health Information (PHI)"** has the same meaning as in 45 CFR §160.103, including:
- Patient medical images (radiology, pathology, dermatology, etc.)
- Patient identification data (name, medical record number, date of birth)
- Diagnostic results and reports
- Treatment plans and clinical notes
- Any PHI processed by the medical device software

1.8 **"Security Rule"** means 45 CFR §§164.200-318.

1.9 **"Unsecured PHI"** has the same meaning as in 45 CFR §164.402.

---

## 2. PERMITTED USES AND DISCLOSURES

2.1 Business Associate shall use and disclose PHI only to:
   - (a) Provide Services to Covered Entity;
   - (b) Perform functions, activities, or services as requested by Covered Entity;
   - (c) As required by law; or
   - (d) As otherwise permitted by this Agreement or expressly authorized in writing by Covered Entity.

2.2 Business Associate shall not use or disclose PHI for any purpose other than as specified in this Agreement or as authorized by Covered Entity.

2.3 Business Associate shall not combine PHI with information received from other sources for marketing, data analytics, or any purpose unless expressly authorized by Covered Entity.

---

## 3. SAFEGUARDS FOR PHI

3.1 **Administrative Safeguards** (45 CFR §164.308)
   - Business Associate implements role-based access control (RBAC) with 4 role levels:
     - Administrator (full access)
     - Clinician (read, write, export patient data)
     - Patient (read own data only)
     - Auditor (audit log access only)
   - Business Associate maintains documentation of workforce authorization and supervision.
   - Business Associate implements security awareness and training procedures (Covered Entity responsible for content).

3.2 **Physical Safeguards** (45 CFR §164.310)
   - Business Associate implements device and media controls.
   - Covered Entity is responsible for physical security of medical device hardware (housed at Covered Entity facilities).
   - Business Associate provides audit logging of all PHI accesses.

3.3 **Technical Safeguards** (45 CFR §164.312)
   - **Access Controls:**
     - Unique user identification with password authentication (minimum 8 characters)
     - Emergency access procedures (documented in security procedures)
     - Audit logging of all authentication attempts and access

   - **Integrity Controls:**
     - Message authentication via HMAC-SHA256 for webhook transmissions
     - Data integrity checks via encryption authentication tags (AES-256-GCM)

   - **Encryption & Decryption:**
     - Encryption at rest: AES-256-GCM (FIPS 197 approved)
     - Encryption in transit: TLS 1.3 mandatory for all webhook endpoints
     - Key management via SecureVault with master key rotation support

   - **Audit Controls:**
     - Immutable audit log (4,096 entries, circular buffer)
     - Tracks all access to PHI: who (user_id), what (operation), when (timestamp), result (success/failure)
     - CRC32 data hash for log integrity verification (never stores actual PHI)
     - Audit log retention: In-memory (production: export to secure archive)

3.4 **Compliance with HIPAA Security Rule:**
   - NexusAI OS Software contains all required HIPAA Security Rule technical controls:
     - ✅ 45 CFR §164.308(a)(1) — Security Management Process
     - ✅ 45 CFR §164.308(a)(3) — Workforce Security
     - ✅ 45 CFR §164.312(a)(1) — Access Controls
     - ✅ 45 CFR §164.312(b) — Audit Controls
     - ✅ 45 CFR §164.312(c) — Integrity Controls
     - ✅ 45 CFR §164.312(e) — Transmission Security
     - ✅ 45 CFR §164.312(e)(2)(i) — Encryption at Rest
     - ✅ 45 CFR §164.312(e)(2)(ii) — Digital Signatures

---

## 4. REPORTING OF SECURITY EVENTS

4.1 Business Associate shall report to Covered Entity:
   - Any Security Incident (unauthorized access, modification, deletion, or disclosure of PHI)
   - Any Breach (Unsecured PHI accessed by unauthorized person)
   - Any system malfunction or security vulnerability
   - Within **24 hours** of discovery (or next business day for non-urgent incidents)

4.2 Reports shall include:
   - Date/time of incident
   - Type of incident (unauthorized access, malware, etc.)
   - Estimated number of individuals affected
   - Extent of PHI compromised (classes of data)
   - Remediation steps taken

4.3 Business Associate shall cooperate fully with Covered Entity's incident response procedures.

---

## 5. TERMINATION & DATA HANDLING

5.1 **Term:** This Agreement is effective as of the Effective Date and shall continue until termination.

5.2 **Termination for Convenience:** Either party may terminate this Agreement with **30 days written notice**.

5.3 **Termination for Cause:**
   - Covered Entity may terminate immediately if Business Associate violates a material term of this Agreement and fails to cure within 10 days.
   - Covered Entity may terminate immediately upon discovery of a Breach that is not promptly remedied.

5.4 **Obligations Upon Termination:**
   - Business Associate shall return or securely destroy all PHI within **30 days** of termination.
   - Business Associate may retain only PHI necessary to comply with legal or regulatory requirements.
   - Business Associate shall certify in writing completion of return/destruction.
   - Business Associate remains liable for PHI breaches occurring during term of Agreement.

---

## 6. SUBCONTRACTORS & AGENTS

6.1 **Subcontractor Requirements:**
   - Business Associate shall not permit any subcontractor or agent to create, receive, maintain, or transmit PHI on behalf of Covered Entity unless:
     - (a) Covered Entity authorizes the subcontractor in writing;
     - (b) Business Associate obtains a Written Business Associate Agreement from the subcontractor that meets or exceeds the terms of this Agreement.

6.2 **Liability:** Business Associate remains liable for any breach by subcontractors.

---

## 7. AUDIT & COMPLIANCE

7.1 **Right to Audit:** Covered Entity may:
   - Audit NexusAI OS software implementation of security controls
   - Access and review audit logs
   - Verify compliance with HIPAA Security Rule
   - Conduct penetration testing or security assessments with 30 days notice

7.2 **Audit Schedule:**
   - Annual compliance audit (Covered Entity responsibility)
   - Quarterly audit log review (recommended)
   - Ad hoc investigations upon incident discovery

7.3 **Business Associate shall provide:**
   - Access to audit logs within 24 hours of request
   - Documentation of all security controls implemented
   - Results of any third-party security assessments
   - Evidence of security patch management

---

## 8. AMENDMENT FOR FDA COMPLIANCE

8.1 **FDA Requirements:** Business Associate shall comply with applicable FDA regulations including:
   - 21 CFR Part 11 (Electronic Records; Electronic Signatures)
   - 21 CFR Part 210 (cGMP requirements, as applicable)
   - IEC 62304 (Medical Device Software)

8.2 **Software Validation:** Business Associate shall:
   - Maintain documentation of software design and validation
   - Perform security testing per NIST standards
   - Provide software bills-of-materials (SBOM)
   - Maintain cryptographic module certifications

---

## 9. REPRESENTATIONS & WARRANTIES

9.1 **Representations:** Business Associate represents and warrants that:
   - It understands and will comply with HIPAA Rules
   - It will use industry-standard security practices
   - It maintains cybersecurity insurance (minimum coverage: $[AMOUNT])
   - It will notify Covered Entity of any acquisition or change of ownership

9.2 **No Warranty:** Business Associate does not warrant that the Services will prevent all security incidents or breaches. Business Associate shall implement reasonable and appropriate safeguards but makes no guarantee of 100% security.

---

## 10. INDEMNIFICATION & LIABILITY

10.1 **Indemnification:** Business Associate shall indemnify and hold Covered Entity harmless from all costs, claims, damages, and expenses arising from:
   - Business Associate's violation of HIPAA Rules
   - Any Breach caused by Business Associate's negligence or willful misconduct
   - Business Associate's failure to implement required security controls

10.2 **Limitation of Liability:** Except for claims arising from Breach of PHI or violation of HIPAA, Business Associate's liability is limited to direct damages not to exceed **[AMOUNT, e.g., $1,000,000]**.

10.3 **Liability Not Limited:** Liability for the following is not limited by this Agreement:
   - Gross negligence or willful misconduct
   - Violation of privacy or security of PHI
   - Intentional disclosure of PHI
   - Death or injury caused by Business Associate's actions

---

## 11. GENERAL TERMS

11.1 **Assignment:** Neither party may assign this Agreement without prior written consent of the other party.

11.2 **Severability:** If any provision is found invalid, the remainder shall remain in effect.

11.3 **Entire Agreement:** This Agreement constitutes the entire agreement between the parties regarding HIPAA compliance and supersedes all prior agreements.

11.4 **Governing Law:** This Agreement is governed by the laws of **[STATE]** without regard to conflict of law principles.

11.5 **Notices:** All notices must be in writing and delivered by:
   - Personal delivery
   - Overnight courier service (FedEx, UPS)
   - Certified mail, return receipt requested

---

## 12. SPECIAL PROVISIONS FOR HIPAA COMPLIANCE

12.1 **Compliance with OCR Guidance:**
   - Business Associate shall monitor and implement OCR audit and enforcement updates
   - Business Associate shall document compliance status quarterly

12.2 **HITECH Act Requirements:**
   - Breach notification: Without unreasonable delay, no later than 60 days after discovery
   - Cost of notification: Covered Entity may charge Business Associate for notification costs if Breach is caused by Business Associate

12.3 **State Law Requirements:**
   - This Agreement shall comply with all state privacy laws including:
     - **California:** CCPA, CPRA requirements for health data
     - **Texas:** Medical Record Privacy Act
     - **New York:** SHIELD Act
   - Business Associate shall provide information to support Covered Entity's compliance with state laws

---

## 13. EXECUTION

**IN WITNESS WHEREOF**, the parties have executed this Agreement as of the date first written above.

**COVERED ENTITY:**

[HOSPITAL/PROVIDER NAME]

By: _________________________________
Name: _______________________________
Title: ________________________________
Date: ________________________________

**BUSINESS ASSOCIATE:**

**NexusAI OS Medical Device Security Stack**

Represented by: _______________________

By: _________________________________
Name: _______________________________
Title: ________________________________
Date: ________________________________

---

## APPENDIX A: ENCRYPTION SPECIFICATIONS

**AES-256-GCM Encryption Standard (NIST SP 800-38D)**
- Key Size: 256 bits (32 bytes)
- IV (Nonce) Size: 96 bits (12 bytes)
- Authentication Tag Size: 128 bits (16 bytes)
- Block Size: 128 bits (16 bytes)
- Mode: Galois/Counter Mode (GCM)

**HMAC-SHA256 Signing (RFC 2104)**
- Hash Algorithm: SHA-256 (FIPS 180-4)
- Key Size: 256 bits (32 bytes)
- Output Size: 256 bits (32 bytes)
- Verification Method: Constant-time comparison

**TLS 1.3 (RFC 8446)**
- Minimum TLS Version: 1.3 (no downgrade allowed)
- Certificate Verification: Required (no self-signed allowed)
- Perfect Forward Secrecy: Enforced
- Cipher Suites: AEAD (CHACHA20-POLY1305 or AES-256-GCM preferred)

---

## APPENDIX B: DATA CLASSIFICATION

**PHI Classifications Covered by NexusAI OS:**
1. Patient Identifiers: Name, MRN, DOB, SSN, insurance ID
2. Medical Images: CT scans, MRI, X-rays, ultrasound, pathology images
3. Clinical Data: Diagnoses, procedures, medications, lab results
4. Administrative Data: Appointment times, provider names, billing information

---

## APPENDIX C: AUDIT LOG RETENTION

**Retention Schedule:**
- In-Memory Audit Log: 4,096 circular buffer entries (continuous rotation)
- Exported Audit Trails: **[SPECIFY: 6 years minimum for HIPAA compliance]**
- Backup Schedule: Daily (preferably encrypted offsite backup)
- Deletion: Secure destruction (encrypted overwrite) after retention period

---

## APPENDIX D: COMPLIANCE CERTIFICATION

Business Associate certifies that NexusAI OS Software implements all required HIPAA Security Rule controls:

- ✅ Administrative Safeguards (§164.308)
- ✅ Physical Safeguards (§164.310)
- ✅ Technical Safeguards (§164.312)
- ✅ Organizational Requirements (§164.316)
- ✅ Breach Notification Rule (§164.400-414)

This certification is valid only if no Breach has occurred. If a Breach is discovered, Business Associate shall provide remediation plan within 5 business days.

---

**END OF BUSINESS ASSOCIATE AGREEMENT**

---

## NOTES FOR IMPLEMENTATION

1. **Customization Required:**
   - Replace [BRACKETS] with specific values for your organization
   - Adjust state law references as appropriate
   - Set damage cap and insurance requirements per your organization's policy
   - Define notification email addresses and escalation contacts

2. **Legal Review:**
   - Have your organization's legal counsel review before execution
   - Ensure compliance with state and federal requirements
   - Verify insurance requirements with your risk management team

3. **Version Control:**
   - Date this agreement
   - Track amendments in a Change Log
   - Maintain signed copies for audit trail

4. **Annual Review:**
   - Review annually for regulatory updates
   - Update for any HIPAA Rule changes from CMS/OCR
   - Amendment required if Services scope changes
