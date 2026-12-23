# Security

**Don't rely on this app yet.** The encryption is new, and nobody outside the project has reviewed
it. What was checked so far is in [docs/REVIEW.md](docs/REVIEW.md); how it works is in
[docs/DESIGN.md](docs/DESIGN.md).

## Report a weakness

Use "Report a vulnerability" under this repository's Security tab, so that only the maintainers see it.
Please don't open a public issue for it. Useful to know: what an attacker needs, what they get, and the
steps or code that show it.

The owner has to turn on private vulnerability reporting in the repository's settings before the first
release. Until then the button isn't there.

## What counts

- Anything that lets a server, a network or an outsider read, forge or silently change a message, file or call.
- Anything that gets the app to use older encryption than version 3 without saying so.
- Getting keys or messages out of a locked app or a copied folder.

What servers can see even when all of it works is listed in section 11 of the design.
