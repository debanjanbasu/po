# Security Policy

## Reporting a vulnerability

Please report security issues through GitHub's private vulnerability reporting
on this repository: **Security** → **Report a vulnerability**. That channel is
private and gives you a way to track the report.

Do not open a public issue for a vulnerability, and do not include exploit
details in a public discussion or pull request.

## What to include

- What the issue affects (component, file, or feature)
- Steps to reproduce
- The impact you observed
- The platform and version you tested on (web, macOS, iOS, Android)

## What to expect

- An acknowledgement within a few days
- A fix or an explanation of why the report is not considered a vulnerability
- Credit in the fix, if you want it

## Scope

`po` is an unreleased, pre-1.0 application. Vulnerabilities in the application
itself are in scope. Vulnerabilities in upstream dependencies are tracked by
Dependabot and handled through the upstream projects.

Encryption, key derivation, and the peer-to-peer record exchange are the
security-critical surfaces; reports about those are prioritised.
