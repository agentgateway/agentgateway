# Security Policy

## Reporting a Vulnerability

To report a vulnerability, [file a private vulnerability report](https://github.com/agentgateway/agentgateway/security/advisories/new).
This report will be privately reviewed by the Agentgateway security team.

**Please do not report security vulnerabilities through public GitHub issues.**
If you aren't sure if an issue is a security vulnerability, it's best to err on the side of caution and report it privately.

### AI-assisted and automated scanning

The purpose of this security policy is to secure the project for the people who use it.

If you are using AI to scan random projects for clout, keep in mind that we already run many AI scanners ourselves.
Almost everything you report is likely to be either invalid or a duplicate.

**We do not give credit for duplicate reports**, including duplicates of issues we have already found internally.

## EU Cyber Resilience Act (CRA) Stewardship

This project is supported under the Linux Foundation CRA stewardship framework, as described at https://www.linuxfoundation.org/security.
Security vulnerabilities should be reported through the mechanisms described above, which we will coordinate with our CRA steward.
For actively exploited vulnerabilities and severe incidents, please use the private reporting mechanism.

## Vulnerability Policy

This policy describes how the project handles security reports.
Project maintainers are responsible for determining whether a report describes a security vulnerability. If you are unsure, report the issue privately: a private report can later be made public, but a public issue cannot be made retroactively private.

The goal of this policy is to distinguish **security vulnerabilities**, which warrant security-specific handling and potentially urgent user action, from ordinary bugs, configuration mistakes, and product limitations.

A CVE is not simply "anything with security impact." We want CVEs to remain a useful signal to users rather than create scanner noise.

### Core principles

* **A vulnerability is something users reasonably need to be urgently informed about.** Hypothetical, highly contrived edge cases are generally bugs rather than vulnerabilities.
* **A vulnerability defeats a promised security boundary.** An attacker must be able to defeat a security boundary that Agentgateway claims to enforce without already possessing equivalent authority. Outcomes caused solely by user configuration, user-written CEL, trusted extensions or services, documented behavior, or already-privileged access are generally bugs, limitations, or user error. However, crossing a boundary between tenants, namespaces, or operator personas may still be a vulnerability when the attacker lacks authority on the affected side of that boundary.
* **Maintainer discretion ultimately applies.** Classification is based on what best helps users, balancing actual risk against CVE and scanner signal-to-noise ratio.
* **User-written policy is the user's responsibility.** If a user writes an incorrect policy, even if it was a reasonable mistake, it is their responsibility to fix it. This does not excuse Agentgateway from correctly enforcing who may create or modify policy and the tenants, namespaces, or personas to which that policy may apply.
* **Poor or ambiguous documentation is not itself a vulnerability.** We may fix documentation and call out in release notes that users should review affected configurations, without issuing a CVE.
* **External policy components are trusted, at least in part.** ext-auth, ext-proc, external rate limiting, and similar configured services are expected to behave correctly. A malicious or incorrectly implemented external policy service is generally not an agentgateway vulnerability.
* **Administrative interfaces are privileged.** Interfaces intended for localhost or trusted operators are not designed as an untrusted security boundary. Exposing them publicly is normally a deployment error.
* **Required privileges matter.** Issues remotely exploitable by an unauthenticated attacker are generally more serious than those requiring authentication, administrative access, infrastructure privileges, or equivalent authority. Existing privileges may reduce an issue's severity unless the issue crosses an additional meaningful security boundary.

### Multi-tenancy

Agentgateway supports sharing a Gateway and control plane between tenants, using Kubernetes namespaces, RBAC, and `ReferenceGrant` as the boundary.
We treat this as a security boundary: a tenant should not be able to read another tenant's secrets, receive their traffic, or change their policies without authorization. Reports of this are generally considered vulnerabilities.

Tenants on a shared Gateway also share its CPU and memory, and all tenants share the control plane.
We validate configuration to limit how much one tenant can affect others, and fix problems when we find them.
However, a tenant with permission to create configuration degrading or crashing a shared component is generally treated as a bug, as it does not expose another tenant's data.

If tenants do not trust each other, we recommend a dedicated Gateway per tenant, so that one tenant's configuration cannot disrupt another tenant's traffic.
The control plane is still shared; if this is a concern, use a separate control plane per tenant, or restrict who can create Agentgateway resources.

### Classification examples

The following are high-level examples intended to explain how we generally apply this policy.
They are neither exhaustive nor guarantees that a similar report will receive the same classification.
Details, exploitability, impact, deployment assumptions, and other context matter; maintainers retain discretion over every classification.

Issues that are generally more likely to be considered vulnerabilities include:

* A request that reliably crashes the gateway.
* A remotely supplied request that causes resource consumption disproportionate to the attacker's effort under realistic deployment conditions.
* Unauthorized cross-namespace Kubernetes writes that violate an intended authorization boundary.
* A tenant or operator persona accessing or modifying another tenant's resources without the required authority.

Issues that are generally more likely to be considered bugs, limitations, or user error include:

* A dangerous but documented default or behavior.
* A user's CEL expression producing unintended behavior, including failing to compile or evaluate as the author expected.
* Configuration that crashes or slows the control plane or a shared Gateway.
* A trusted ext-auth, ext-proc, or external rate-limiting component acting maliciously.
* A user explicitly configuring an administrative interface to listen on a publicly reachable address.
* LLM Guardrails not applying in the way a user intended. LLM Guardrails are best-effort and attempt to block/mask data where it can. 
  However, this is a deny-list, not an allow-list, which will always have surfaces that are not fully covered.
