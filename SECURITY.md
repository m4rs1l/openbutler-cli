# Security policy

## Reporting a vulnerability

Report suspected vulnerabilities privately: GitHub's private vulnerability
reporting for this repository when it is enabled (Security → Report a
vulnerability), otherwise through the maintainer's GitHub profile. Do not
open a public issue. Include the affected component, a reproduction, and
the impact you expect; reports are acknowledged, and fixes and disclosure
timing are coordinated from there.

## Scope and trust model

The client is not the trust boundary. It prints the state the daemon
computes and holds only its own device-session token in
`credential.json` (written private, never a password). Accounts, provider
keys, approvals and execution all live in the daemon, so a compromised
client cannot widen what the host allows. Remote hosts are reached over
the wire contract pinned from the protocol repository.

## Supported versions

Fixes land on the main branch of this repository; releases are cut from
tagged commits. The wire version moves only with a protocol major bump
(see the protocol repository's README).
