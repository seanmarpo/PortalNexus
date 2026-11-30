# Security Policy

PortalNexus handles Jagex account login tokens, so security reports are taken seriously.

## Reporting a vulnerability

**Please do not open a public issue for security problems.**

Report vulnerabilities privately through GitHub: go to the repository's **Security** tab and choose **Report a vulnerability**. Include:

- what the issue is and what an attacker could do with it,
- steps to reproduce (OS, PortalNexus version),
- any logs, with tokens and account details removed.

You should get a response within a week. Once a fix is released, the advisory will be published and you'll be credited unless you'd rather not be.

## Supported versions

Only the latest release receives security fixes.

## Scope

In scope: anything in this repository, including how tokens are stored (OS keyring and the `credentials.json` fallback), the login flow, IPC commands exposed to the UI, download integrity checks, and the release workflow.

Out of scope: vulnerabilities in Jagex services, RuneLite, or the OS keyring itself. Please report those to their maintainers.
