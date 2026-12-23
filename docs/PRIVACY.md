# What the app does with data

This describes what the code does. It isn't a privacy policy: whoever runs the servers has to write one,
with their name, place and contact, and have it checked. The app stores ask for it too.

## On the device

Chats, files that were opened, keys and settings. Everything but the theme and similar settings is
encrypted with a secret from the system's own key storage. Signing out deletes it.

## On the chat server

Encrypted: messages, files, reactions, who answers what, the history backup and the keys of a call.

Readable: account names, display names and profile pictures, a hash of the password, device names, who is in which
chat, chat names and pictures, read marks, when and how much someone sends, who calls whom and when,
and IP addresses for as long as the server's settings say.

## On the media server

Encrypted sound and pictures, IP addresses, times, and who takes part, by their chat address.
It learns a hash in place of the chat's name.

## Not there at all

No analytics, no advertising, no crash reports to anyone, no upload of contacts, no phone number, no
e-mail address, no other companies' servers. Fonts and pictures come with the app.
