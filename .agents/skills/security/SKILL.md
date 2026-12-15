---
name: security
description: Describe what this skill does and when to use it. Include keywords that help agents identify relevant tasks.
---

<!-- Tip: Use /create-skill in chat to generate content with agent assistance -->

This skill provides security guidance across three domains: healthcare data compliance, application-level security, and infrastructure/OS hardening. Read the relevant sections based on the task at hand. If the task spans multiple domains (most healthcare systems do), read all applicable sections.

1. Healthcare Data Compliance (HIPAA & Beyond)
Healthcare systems that touch patient data are regulated. Security is not optional — it is a legal and ethical obligation.
Core HIPAA Requirements
The HIPAA Security Rule has three safeguard categories. Every system handling PHI must address all three:
Administrative safeguards — policies and procedures that govern who can access PHI and under what conditions. This includes workforce training, risk assessments, contingency planning, and designating a security officer. When building a healthcare AI platform, document which AI agents can access PHI, what data flows look like end-to-end, and how you handle Business Associate Agreements (BAAs) with cloud providers and third-party services.
Physical safeguards — controls on physical access to systems that store or process PHI. For cloud-native healthcare platforms, this translates to selecting cloud providers with SOC 2 Type II and HIPAA BAA support (AWS, GCP, Azure all offer this). For traditional OS deployments in hospital environments, this means securing server rooms, workstation locks, and endpoint device policies.
Technical safeguards — the engineering controls. These are where most of this skill's guidance applies:

Access control: Unique user IDs, emergency access procedures, automatic logoff, encryption/decryption mechanisms. Implement RBAC at minimum; ABAC is preferred for fine-grained clinical workflows (e.g., "only the treating physician can view this patient's psychiatric notes").
Audit controls: Log every access to PHI — who accessed what, when, from where, and what action was taken. Logs must be tamper-evident, retained for 6 years minimum, and reviewable.
Integrity controls: Mechanisms to ensure PHI is not altered or destroyed improperly. Use checksums, digital signatures, and database-level integrity constraints.
Transmission security: Encrypt PHI in transit. TLS 1.2+ is the floor; TLS 1.3 is preferred. For internal service-to-service communication in microservice architectures, use mTLS.

PHI Data Handling Rules
When designing data flows in a healthcare AI platform:

Classify data at the schema level. Tag every field in your data model as PHI, PII, or non-sensitive. This classification drives encryption, access control, and audit decisions downstream.
Minimize PHI exposure. AI agents and workflow automation components should receive the minimum data necessary to perform their function. If an agent only needs a patient's age and diagnosis code, do not pass the full medical record.
De-identification standards. When using patient data for analytics, model training, or reporting, apply HIPAA Safe Harbor (remove 18 identifiers) or Expert Determination methods. Document which method was used and retain the determination.
Data retention and disposal. Define retention periods for every data category. Implement automated purging with cryptographic erasure where possible (encrypt data with a per-record key, then destroy the key).

Compliance Documentation
Maintain these documents and keep them current:

Risk Assessment — conduct annually at minimum, or after any significant system change. Use NIST SP 800-30 methodology. Identify threats, vulnerabilities, likelihood, and impact for each system component.
System Security Plan (SSP) — describes the system boundary, data flows, security controls, and responsible parties.
Incident Response Plan — defines what constitutes a breach, who is on the response team, notification timelines (HIPAA requires notification within 60 days of discovery), and remediation procedures.
Business Associate Agreements — required for every third party that can access PHI. This includes cloud providers, analytics vendors, and AI model hosting services.

HITRUST and SOC 2 Alignment
If the platform targets enterprise health systems, plan for HITRUST CSF certification and SOC 2 Type II attestation. These are often buyer requirements. Start with SOC 2 Type II (less expensive, 3–6 month process) and layer HITRUST on top. Use a compliance automation platform (Vanta, Drata, or Secureframe) to maintain continuous evidence collection rather than scrambling before audits.

2. Application-Level Security
These practices apply to both the healthcare AI platform and any user-facing or API-driven application layer.
Authentication & Authorization
Authentication (who are you?):

Implement multi-factor authentication (MFA) for all user accounts. TOTP or WebAuthn/FIDO2 are preferred; SMS-based MFA is acceptable but weaker.
Use established identity providers rather than rolling custom auth. OAuth 2.0 + OpenID Connect is the standard pattern. For healthcare, consider SMART on FHIR for EHR-integrated authentication.
Session management: use short-lived tokens (15-minute access tokens, 7-day refresh tokens with rotation). Invalidate all sessions on password change.
Service-to-service auth: use mutual TLS or signed JWTs with short expiry. Never use long-lived API keys for production service communication.

Authorization (what can you do?):

Implement Role-Based Access Control (RBAC) as the baseline. Define roles that map to real clinical and administrative functions: clinician, billing specialist, system administrator, AI agent, etc.
For fine-grained needs (common in healthcare), layer Attribute-Based Access Control (ABAC) on top. Attributes might include: user role, department, patient relationship, data sensitivity level, time of day, and request context.
Enforce authorization at the API layer, not just the UI. Every API endpoint should verify permissions independently — never trust that the frontend has already checked.
For AI agents in the workflow platform: define explicit permission boundaries for each agent. An agent that processes prior authorizations should not have access to clinical notes unless explicitly required.

Encryption
At rest:

Encrypt all PHI and PII at rest using AES-256. Use envelope encryption — encrypt data with a data encryption key (DEK), then encrypt the DEK with a key encryption key (KEK) managed in a KMS (AWS KMS, GCP Cloud KMS, Azure Key Vault, or HashiCorp Vault).
For databases: enable Transparent Data Encryption (TDE) and consider application-level encryption for highly sensitive fields (e.g., SSN, psychiatric notes). Application-level encryption provides defense-in-depth if the database is compromised.
For file storage: encrypt objects server-side with customer-managed keys.

In transit:

TLS 1.3 for all external connections. TLS 1.2 is the minimum acceptable version.
mTLS for internal service-to-service communication in microservice architectures.
Certificate management: use automated certificate rotation (Let's Encrypt for external, internal PKI for service mesh).
Pin certificates in mobile applications if applicable.

API Security

Input validation: Validate all inputs server-side. Use allowlists, not denylists. Validate data types, ranges, lengths, and formats. For healthcare data, validate against FHIR resource schemas where applicable.
Rate limiting: Implement per-user and per-IP rate limits. Use token bucket or sliding window algorithms. Set tighter limits on authentication endpoints to prevent brute force.
Output encoding: Encode all output to prevent XSS. Use context-appropriate encoding (HTML, JavaScript, URL, CSS).
CORS: Configure restrictive CORS policies. Never use * for allowed origins in production.
API versioning and deprecation: Version your APIs. When deprecating, give consumers at least 6 months notice and monitor usage before removal.
Request signing: For critical operations (payment processing, PHI access), require request signing with HMAC or RSA signatures to ensure integrity and non-repudiation.

Secure Coding Practices

Dependency management: Pin dependency versions. Run automated vulnerability scanning on every build (Dependabot, Snyk, or Trivy). Establish a policy for patching critical CVEs within 48 hours, high within 7 days.
Secrets management: Never commit secrets to source control. Use a secrets manager (Vault, AWS Secrets Manager, GCP Secret Manager). Rotate secrets on a defined schedule and on any suspected compromise.
SQL injection prevention: Use parameterized queries or ORM frameworks exclusively. Never construct SQL from string concatenation.
Error handling: Never expose stack traces, internal paths, or system details in production error responses. Log detailed errors server-side; return generic messages to clients.
Code review requirements: All code touching security-critical paths (auth, encryption, PHI access, payment) requires review by at least two engineers, one of whom has security expertise.

AI-Specific Security Considerations
For healthcare AI platforms with multi-agent architectures:

Prompt injection defense: If agents process external input (patient forms, faxed documents, EHR data), sanitize inputs before passing to LLMs. Use structured prompts with clear delimiters between system instructions and user content. Monitor for attempts to override agent instructions.
Model output validation: AI-generated clinical content (prior auth letters, clinical summaries) must pass through validation before any clinical use. Never auto-submit AI-generated content without human review in clinical workflows.
Agent isolation: Each AI agent should run in its own security boundary with least-privilege access. An agent compromise should not cascade to other agents or the core platform.
Audit trail for AI actions: Log every AI agent action with the input received, output produced, model version used, and confidence scores. This is both a security and a clinical safety requirement.
Data leakage prevention: Ensure AI agents cannot inadvertently expose one patient's data in another patient's context. Use strict session isolation and context management.


3. Infrastructure & OS Security
Traditional OS Hardening
For systems where you control the operating system (bare metal, VMs, or base images):
Kernel hardening:

Enable kernel Address Space Layout Randomization (KASLR).
Enable and enforce SELinux or AppArmor policies. Do not set to permissive mode in production.
Disable unused kernel modules (/etc/modprobe.d/blacklist.conf). Minimize the attack surface by removing modules for hardware not present.
Set kernel.randomize_va_space=2 for full ASLR.
Restrict kernel pointer leaks: kernel.kptr_restrict=2 and kernel.dmesg_restrict=1.
Disable kernel module loading after boot if the system's function is fixed: kernel.modules_disabled=1.
Enable Secure Boot to ensure only signed kernels and bootloaders execute.

User and access management:

Disable root SSH login. Use key-based authentication only; disable password authentication.
Implement sudo with specific command allowlists rather than blanket ALL permissions.
Set password policies: minimum 12 characters, complexity requirements, lockout after 5 failed attempts.
Audit privileged access: use auditd to log all sudo usage, file access to sensitive paths, and user management commands.
Remove or lock default and service accounts that are not needed.

File system security:

Set appropriate mount options: noexec, nosuid, nodev on /tmp, /var/tmp, and any user-writable partitions.
Set umask to 027 or 077 for service accounts.
Enable file integrity monitoring (AIDE, OSSEC, or Tripwire) on critical system files and binaries.
Encrypt sensitive partitions with LUKS. Use TPM-backed key storage where available.

Service minimization:

Disable and remove all services not required for the system's function.
Run each service as a dedicated non-root user.
Use systemd hardening options: ProtectSystem=strict, ProtectHome=yes, PrivateTmp=yes, NoNewPrivileges=yes, CapabilityBoundingSet=.

Network Security
Firewall configuration:

Default deny on all inbound traffic. Explicitly allow only required ports and source ranges.
Use host-based firewalls (iptables/nftables) as defense-in-depth even behind network firewalls or security groups.
Separate management traffic from application traffic. Management interfaces (SSH, monitoring) should be on a dedicated network segment.

Network segmentation:

Segment networks by trust level and data sensitivity. At minimum, separate: public-facing (DMZ), application, database, and management tiers.
For healthcare platforms: isolate the PHI data tier in its own VPC/subnet with strict ingress/egress rules. Only the application tier should reach it — never direct internet access.
Implement micro-segmentation for container environments using network policies (Kubernetes NetworkPolicy, Calico, or Cilium).

Zero Trust architecture:

Do not assume internal network traffic is trusted. Authenticate and authorize every request, even between internal services.
Implement service mesh (Istio, Linkerd) for automatic mTLS, traffic policies, and observability in microservice environments.
Use identity-aware proxies for administrative access to internal tools (BeyondCorp model).

Container & Cloud Security
For cloud-native healthcare AI platforms:

Image security: Use minimal base images (distroless, Alpine). Scan images on every build and block deployment of images with critical or high vulnerabilities. Sign images and verify signatures before deployment.
Runtime security: Run containers as non-root. Drop all Linux capabilities and add back only what is needed. Use read-only root filesystems. Set resource limits (CPU, memory) to prevent noisy-neighbor and DoS scenarios.
Orchestration security (Kubernetes): Enable RBAC, use Pod Security Standards (restricted profile), enable audit logging, rotate service account tokens, and use network policies to restrict pod-to-pod communication.
Cloud IAM: Follow least-privilege for all cloud IAM roles. Use workload identity federation instead of long-lived service account keys. Enable CloudTrail/Cloud Audit Logs and set up alerts for privilege escalation or unusual API calls.
Infrastructure as Code security: Scan Terraform/CloudFormation templates for misconfigurations before apply (Checkov, tfsec). Require pull request review for all infrastructure changes.

Monitoring, Logging & Incident Response
Logging architecture:

Centralize logs in a SIEM or log aggregation platform (Splunk, Elastic, or cloud-native options).
Log these events at minimum: authentication success/failure, authorization decisions, PHI access, admin actions, system errors, configuration changes, network connection events.
Structure logs as JSON with consistent fields: timestamp (UTC), event type, actor, resource, action, outcome, source IP.
Retain security logs for at least 6 years (HIPAA requirement). Ensure logs are write-once or append-only to prevent tampering.

Monitoring & alerting:

Alert on: multiple failed auth attempts, PHI access outside business hours, privilege escalation, configuration changes to security controls, new admin accounts, unusual outbound network traffic.
Implement anomaly detection on access patterns — a billing specialist suddenly accessing clinical notes in bulk is a red flag.
Monitor system integrity: unexpected process launches, file changes to system binaries, unauthorized network listeners.

Incident response:

Follow a structured framework (NIST SP 800-61): Preparation → Detection & Analysis → Containment → Eradication → Recovery → Post-Incident Review.
For healthcare platforms: if PHI may be compromised, activate the HIPAA breach notification process. Start the 60-day clock from the date of discovery.
Maintain a contact list for incident response: security team, legal counsel, compliance officer, breach notification recipients (HHS OCR, affected individuals, media if >500 individuals affected).
Conduct tabletop exercises quarterly to rehearse incident response procedures.


4. Security Architecture Decision Guide
When designing or reviewing a system, walk through these questions:

What data does this system handle? Classify it (PHI, PII, sensitive, public). This determines which controls apply.
Who and what needs access? Map users, services, and AI agents to the data they require. Apply minimum necessary.
What are the trust boundaries? Draw them explicitly. Every crossing of a trust boundary needs authentication, authorization, input validation, and logging.
What happens if this component is compromised? For each component, identify the blast radius and design containment. A compromised AI agent should not give access to the database tier.
How will you know if something goes wrong? Ensure every security-relevant event is logged, alerts are configured, and someone is on-call to respond.
How do you prove compliance? Every control should produce evidence that can be presented during an audit — logs, configurations, policies, test results.


Quick Reference: Security Checklist for New Features
Before shipping any new feature or component, verify:

 Data classification completed for all new data fields
 Authentication required for all new endpoints
 Authorization checks enforced at the API layer
 Input validation implemented server-side
 PHI encrypted at rest and in transit
 Audit logging added for security-relevant actions
 Dependencies scanned for known vulnerabilities
 No secrets hardcoded in source code
 Error messages do not leak internal details
 Rate limiting configured for public-facing endpoints
 If AI-involved: prompt injection defenses and output validation in place
 Documentation updated (SSP, risk assessment if scope changed)
