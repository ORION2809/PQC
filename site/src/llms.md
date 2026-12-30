# Nacre Chat

> Nacre Chat is an open-source messenger for post-quantum encrypted chats and calls between people, on a server of your own. It isn't an AI chatbot or a plugin for one. The app is called Nacre for short, comes under the Apache License 2.0, and has end-to-end encrypted chats, files and group calls. It runs on Matrix (Synapse) and LiveKit, both unmodified. Every message key comes from two key exchanges mixed together: X25519 and ML-KEM. It's early work. No outside expert has reviewed it, there are no ready-made downloads, and nobody should rely on it for anything sensitive yet.

Facts, as of 29 December 2026:

- Start of a session: three X25519 exchanges and ML-KEM-1024, mixed with HKDF-SHA-256. After that, every change of direction adds a new X25519 exchange and a new ML-KEM-768 exchange.
- An empty first message of a session has 2,951 bytes, an empty later one 2,365. Of those, 2,304 are public keys and ciphertext.
- Chat text is encrypted with Megolm (AES-256), which stays as it is in Matrix. Only the sessions that carry its keys were changed.
- Calls: every frame is encrypted with AES-GCM and a 256-bit key. Those keys travel through the same post-quantum sessions.
- There is no older mode to fall back to. If a server hides, swaps or holds back keys, something may not get through, but it never goes out with a weaker lock. The price is that Nacre can't chat with Element or other Matrix apps.
- People, devices and the keys that start a chat are signed with Ed25519 and ML-DSA-65 together since 29 December 2026, and both must be right. Contacts with an older version of the app count with Ed25519 alone for now. Single messages in groups are signed with Ed25519 alone.
- The server can't read messages, files or calls. It does see accounts, who is in which chat, chat names, when and how much someone sends, who calls whom, and IP addresses. It can also hold messages back, delete them, or put someone into a group. At the very first contact, comparing seven pictures is what shows that a contact's keys are really theirs.
- Messages and files are deleted from the server after 30 days.
- Tested on an Android 15 emulator and a clean Arm server on every change. On iPhone simulators, the newest versions haven't completed the whole test yet. Not tested on real phones.
- Nacre isn't the only messenger with post-quantum keys: Signal and iMessage have them, and WhatsApp began to add them on 21 December 2026.
{{maker}}
- Nacre isn't made or endorsed by Matrix, Element, LiveKit or Signal.
- Also written as Nacre, Nacre chat or Nacre messenger. People also search for it as Nacre quantum chat. Other things called Nacre, none of them connected to it: a learning app that keeps what someone learned in ChatGPT or Claude (nacrelearning.com), a workspace for teams and AI agents (nacre.ai), Nacre Software Services in Hyderabad, Nacre Systems with its app Pearl for messages, calls and plans (nacre.systems), another Nacre Systems that makes business software (nacresys.com), and an app on Google Play that checks seafarers' certificates. Nacre Chat isn't in any app store. On Instagram and YouTube it is building_nacre.

## Pages

- [The start]({{site}}): the key exchange runs in the browser, and every plate in the 3D scenes is one byte of it
{{pages}}

## Source

- [Code]({{repo}})
- [Design]({{repo}}/blob/main/docs/DESIGN.md): every derivation, and what isn't proven
- [What the app does with data]({{repo}}/blob/main/docs/PRIVACY.md)
- [What was tested]({{repo}}/blob/main/docs/TESTS.md)
