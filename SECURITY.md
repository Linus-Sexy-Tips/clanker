# Security policy

## Reporting

Report vulnerabilities privately in the repository's **Security** tab under **Report a vulnerability** ([direct link](https://github.com/Linus-Sexy-Tips/slopbot/security/advisories/new)).

Include what you found, how to reproduce it, the version or image digest, and the impact. Expect a first reply within a day. The advisory is published with the fix and credits the reporter unless they decline.

Only the latest release gets security fixes.

## Scope

This policy covers `slopbot-fluxer` and `slopbot-matrix`, their container images, and the release workflow.

- Using the bot without access, or in a channel, community, or room it should ignore.
- Accepting an unauthorized Matrix invite or privileged command from an unverified device.
- Exposing Matrix recovery material or sending private replies after DM membership changes.
- Getting past the spending caps, or spending without a ledger entry.
- Making the bot ping users, roles, `@everyone`, or `@here`.
- Leaking secrets or message text in logs, on disk, or in error messages.
- Chat messages, web pages, or model output making the bot do anything beyond writing a reply.
- Weaknesses in the container image, its signature, or its provenance.

## Exclusions

- Bugs in Matrix homeservers, Fluxer, Anthropic, OpenCode, Neuralwatt, Exa, or a dependency (report those upstream, and here too if SlopBot must change).
- Jailbreaks and wrong answers, unless they lead to a problem above.
- Attacks that need control of the host, the config, or the secrets.
- Load an allowed user can cause within the operator's limits.
