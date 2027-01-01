**This is an early version, for trying out and not for secrets.** Nobody outside the project has reviewed its encryption. Please don't use it for anything that could hurt someone if it were read.

Nacre Chat is an app for chats and calls on a server that you or someone you know runs. There is no public server behind it.

## If you run the server

1. [Set up your own server](https://orion2809.github.io/PQC/self-host-encrypted-chat/) on one Ubuntu 24.04 machine.
2. Make an invite code for each person with `sudo nacre-invite 1 168`. It holds for a week.
3. Send your people three things: your server's name, their code, and this address, which always has the newest app: <https://github.com/ORION2809/PQC/releases/latest/download/Nacre-android.apk>

## If someone invited you

1. On your Android phone (Android 10 or later, 64-bit, as nearly all phones since 2018 are; a few cheap ones aren't, and Android says there that the app isn't compatible), download **Nacre-android.apk** (about 40 MB) below and open it.
2. Android asks whether your browser may install apps. Allow it, and press *Install* when it asks again. If Play Protect says that it doesn't know the app, look at the fingerprint below first, then choose to install it anyway. Afterwards you can take the browser's permission away again. In some countries Android refuses apps from developers whom Google doesn't know, until you switch on a setting for experienced users. That takes a day. Choose it for good there and not for seven days, or Android refuses the next version.
3. Type the server's name, choose a username and a password, and press *Create account*. The app then asks for your invite code. Keep the recovery key that you get: nobody can reset it for you.

**You have an older version already?** Install this one over it. Your chats stay. Don't remove the old app first, because it holds your only copy of older messages. If Android refuses the new one, switch on that setting for experienced users again.

## Is it the right file?

- SHA-256 of the file: `@SUM@`
- SHA-256 of the key that signed it: `@KEY@`. It's the same for every version.
- With [GitHub's own tool](https://cli.github.com) anybody can see which commit the file was built from: `gh attestation verify Nacre-android.apk --repo ORION2809/PQC`

## What to expect

- Messages and files leave the server after 30 days, unless whoever runs it chose otherwise. Your phone keeps them, except for files that you didn't open in that time, if they're over 25 MB or very many came at once.
- On your phone it's called Nacre.
- Nothing arrives after you swipe the app away, until you open it again. With app lock on, nothing arrives once it has locked.
- The app can't talk to Element, Signal or anything else.
- This version was installed and used for chats and video calls on emulators with Android 10 to 16 before it came here.@UPDATED@
- Update all of your devices. Somebody you block, a chat you mute or a name you change on one with an older version can come back.
- The server can see who talks to whom and when. [The full list](https://orion2809.github.io/PQC/what-a-chat-server-sees/)

A bug: [open an issue](https://github.com/ORION2809/PQC/issues). A weakness: please use *Security → Report a vulnerability* and not a public issue.

Version @VERSION@. Built and tested by GitHub from the commit below. Most of the code was written with AI. Apache License 2.0; the licences of all parts are in the app under Settings, Licences.
