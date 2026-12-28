# Our own security review, 23 December 2026

A second pass on 24 December 2026 found what is still open: [REVIEW-2.md](REVIEW-2.md).

A second, separate pass over the code, made by an AI model like the code itself. **It doesn't replace the
outside review by a cryptographer that this project still needs.**

The v3 key agreement, its ratchet and the refusal of anything classical held up. The weak spots were around
them. All are fixed; the last column says how that is checked.

| Was | Now | Checked by |
|---|---|---|
| The media server could play its own sound under a contact's name | Every track must open with the sender's key, and its sender must be in the call | Interface test, [result](evidence/interface/forged-media.json). With the protection taken out, the same test shows and plays the stranger |
| A third person slipped into a chat for two wasn't shown | Shown as a chat with three, and nothing is sent | Interface test |
| A new recovery key left the old one working on the server's copy | The old entries go; "Someone saw my recovery key" makes new keys | Interface test, except the removal of the old entries: reading |
| A quote could show unencrypted words that the server wrote | Marked as not encrypted | Interface test |
| A made-up device or a fake outage got messages sent that nobody could open | Only approved devices count, and the queue checks again | Interface test for the outage and the empty list, reading for the device |
| Call keys and rings were taken from someone whose identity changed | Refused until accepted | Reading only |
| The server could stretch how long a room key is used | At most a day or 100 messages | matrix-sdk-crypto test |
| Inviting someone could pass on older keys if the server changed a setting | Switched off | Reading only |
| Quotes and edits of a disappearing message stayed visible | They go with it | Reading only |
| On iPhone the device secret could move with a backup | "This device only" | Reading only |

Known and accepted: the server sees who writes to whom and when; the page's own rules allow connections to
any https address, because people choose their server; copies of an ML-KEM key's seed can stay in memory that isn't
in use any more. (libcrux itself wipes its keys since version 0.0.13, which the app uses.)
