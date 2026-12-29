# Decisions

The owner asked for no questions on this work, so each choice is logged here with its reason.

| # | Choice | Why |
|---|---|---|
| 1 | Post-quantum only; no chat with ordinary Matrix apps | A fallback is what a downgrade attack aims for |
| 2 | Hybrid X25519 with ML-KEM-1024 at setup and ML-KEM-768 per ratchet step | Safe if either holds; same split as Apple's PQ3 |
| 3 | Full KEM exchange at each step, not Signal's spread-out one | Much simpler to review; Olm messages are few. Costs about 3 KB each |
| 4 | `libcrux-ml-kem`, always its portable code | Best covered by machine proofs; ARM code is not. Slower, still well under a millisecond expected; to be measured |
| 5 | Version 3 lives in vodozemac next to versions 1 and 2, and in the SDK behind one feature | Upstream security fixes stay easy to merge, and upstream's own tests keep running |
| 6 | Classical key backup, QR sign-in and dehydrated devices off | Each leaves secrets wrapped to X25519 alone |
| 7 | Own backup format: symmetric AES-256 key kept in secret storage | Nothing for a quantum computer to break |
| 8 | Signatures stay Ed25519 for now | Forging needs a quantum computer at the time of the chat, not later. ML-DSA is the next step |
| 9 | One code base: Rust core, web interface in Tauri 2 | Runs on iPhone, Android and desktop, and can be tested here with real servers. Two native apps would double the work and the iPhone one can't be built here |
| 10 | Working name Nacre; names on the wire use `io.github.orion2809` | A namespace the owner controls. The name needs a trademark check before launch |
| 11 | Calls always go through LiveKit, two people included | One tested path, and callers don't learn each other's IP address |
| 12 | Reactions, and which message a reply, edit or reaction belongs to, are encrypted | Ordinary Matrix sends both in the clear. The server no longer groups them, which the app doesn't need |
| 13 | Reactions and edits that arrive unencrypted are ignored, and unencrypted messages are never shown as messages | The server could have written them |
| 14 | A contact whose identity changed gets nothing until the user accepts it, also when it was never verified | A warning that can be overlooked doesn't stop a server that swaps keys |
| 15 | Only devices that their owner approved can send and receive | A server or a thief with the password can't add a silent device |
| 16 | Backup uses XChaCha20-Poly1305 and keeps what is known of each key's sender | Nothing to break with a quantum computer, and the server can't slip keys in |
| 17 | A request to compare emoji goes straight to the contact's approved devices | Sent into the chat, it could arrive before its room key and get lost |
| 18 | New sender keys at least daily and every 100 messages | Limits what one leaked key opens; the usual week is long |
| 19 | Interface and calls are tested in Electron, a full Chromium | Playwright's own browsers can't be downloaded on this network |
| 20 | Emulator tests run on GitHub's Linux and Mac machines | The cloud computer has no KVM, can't reach Google's SDK site, and isn't a Mac |
| 21 | People see messages from their invitation on | With "from joining", the first message of a new chat would never arrive. Someone invited is someone chosen |
| 22 | A message isn't sent when the server hands over no fitting key for anyone in the chat | It would look sent, and nobody could open it |
| 23 | The sender's device deletes a disappearing message for everyone; others may do it an hour later | The server can't read the time, and other devices hide it on time anyway |
| 24 | A device that was removed elsewhere clears everything it holds | A stolen phone shouldn't keep the chats |
| 25 | A call between two people ends when one leaves | Nobody expects to stay alone in it |
| 26 | Call media uses AES-GCM with 256-bit keys, not LiveKit's usual 128 | Leaves a safe margin against a quantum search |
| 27 | "Start over" for people who lost their password's devices and their recovery key: a new identity, and every contact sees a warning | The alternative is a locked account. Old messages stay closed, and nobody can do it unseen |
| 28 | On Android the app trusts a built-in list of certificate issuers | The system's list is out of reach for the engine there, and a company or an attacker can add to it |
| 29 | A call whose connection had to be rebuilt gets a new one, with a new ticket | The media server sometimes kept passing nothing on after it had been frozen |
| 30 | A test build can be steered from this computer only; a release build has no such code | The same test should run in the real app on each system |
| 31 | The app reads who is in a call from the chat, not from the media server, and treats every incoming track as encrypted | The media server could otherwise speak under a contact's name |
| 32 | Nothing is sent to a chat for two that has a third person in it | The server decides who is a member. People expect two there |
| 33 | An answer that makes no sense counts as a refusal, not as a lost connection | A server could otherwise get a message queued that nobody can open |
| 34 | On iPhone the device secret is stored for "this device only" | Otherwise it moves to a new phone with a backup |
| 35 | An answer counts as having read what came before it, also with read receipts turned off | The read mark stands at one message only, so it would go away as soon as someone answers. Whoever answers shows it anyway |
| 36 | On Android, back asks the page what lies on top, and in the list of chats it puts the app in the background | The framework only knows the page's history, so back closed the chat under an open dialog, and could end a call |
| 37 | On Android a call runs in a foreground service with a notice that says only that there is a call | Android takes the microphone from an app in the background after a minute |
| 38 | On an iPhone a finger from the left edge goes back, made in the page | The app is one page, so the system's own gesture would animate the wrong thing. The same rules as Android's back button decide what closes |
| 39 | The app asks for a new person's devices as soon as it learns that they're in a chat | Upstream waits for the next sync of the encryption connection, up to 30 seconds. Until then their messages couldn't be opened |
| 40 | On Android the app stays connected in the background, with a notice, instead of being woken by a push service | Google's service would learn when each person gets a message. It can be turned off. An iPhone has no such way: it needs Apple's push, see HOSTING.md |
| 41 | The Android test draws the emulator's screen with Mesa instead of the emulator's own SwiftShader | SwiftShader crashed the emulator in five of six long runs, once with the same app code that passed with Mesa. The crash trace points into its generated drawing code, not into the app |
| 42 | The app keeps at most four connections open to each of its databases | The library's usual number grows with the processor and could come near the 256 open files that an iPhone allows an app. With too few files left, sending stops working |
| 43 | Asking the server for keys stops after three tries of ten seconds | A message waits for it. The library's usual setting asks a failing server again for 15 minutes, and the person saw nothing. Now the app says that the message wasn't sent |
| 44 | A device asks again for a call key that didn't arrive | On a busy Android emulator one key got lost once, and that person stayed silent and dark for the others until someone joined or left |
| 45 | The test server runs on one always-free Arm machine at Oracle, set up by one file | The owner chose Oracle. One file means the server can be made again at any time, and that nothing on it was typed by hand |
| 46 | Until there is a domain, the server is named by its address through sslip.io | It costs nothing and needs no account. The name can't change later, so a real launch starts with a name of its own |
| 47 | Caddy answers https on that server, in a pinned version of its own | Ubuntu 24.04, the newest that Oracle had listed, has no ML-KEM for TLS in its nginx. Chats don't need it, but names and passwords on the way to the server do |
| 48 | Calls also get through on port 443 alone | Many offices and hotels let nothing else out. nginx tells the two kinds of traffic apart by the name that is asked for |
| 49 | The server fetches its updates from the branch `deployment`; GitHub doesn't push them | A key to the server in a public repository's workflows would be the weakest spot of all. This way there is none, and no port has to be open for it |
| 50 | The server deletes messages and files after 30 days, and there is no other backup | The owner chose it: a break-in finds little, and the free disk doesn't fill up. A lost phone takes the older history with it, and the app says so |
| 51 | Files are fetched when their message arrives | Otherwise one that nobody opened within 30 days would be gone |
| 52 | No copies of the whole disk at the host | They would bring deleted messages back. If the disk is lost, accounts have to be made again, and people still have their history |
| 53 | The app opens from what it has on the device: the server's address, the chats and whether there is a recovery key | Without a connection it asked for a new recovery key instead, and on a slow line it showed the form for a new account. Where the server lives is still looked up, but afterwards and for the next start |
| 54 | A call that nobody answers ends after 50 seconds; a group call waits | The other phones ring for 45. A group call is a place that people come to later |
| 55 | The server's goodbye for a device stays in place for 30 seconds after it left a call | A message from a bad connection can arrive late and put the device back into the call. Then the chat said for hours that a call was going on |
| 56 | Signing out also ends the app lock, and whoever forgot the passcode can delete everything on the device | The next account on the device was locked with a passcode that belonged to someone else. Deleting shows nothing to whoever holds the phone; the account and the other devices keep their messages |
| 57 | A forwarded message says “Forwarded”, inside the encryption, and not who wrote it | Without a mark it read as the forwarder's own words. Whose words they were is theirs to tell |
| 58 | Several files, one of them too big: the others go, and the window keeps the one that didn't | Trying again sent the first ones twice |
| 59 | Of a long chat the app draws the newest 120 messages, and more while someone scrolls back | Each new message took longer the longer the chat was: 48 ms for the styles alone at 400 messages, now 3 |
| 60 | A call in a chat for two says how it ended: missed, no answer, or how long it took | An unanswered call looked like one that took place. The app works it out from who went into the call; nothing more is sent |
| 61 | A message whose time ran out leaves nothing behind; one that somebody took back says so until its time is over | Both are the same on the server, so each device remembers when a message ends |
| 62 | The search takes what is typed as words, not as a query language, needs all of them, and finds the beginnings of words | A bracket made it fail without a word, and any one of the words was enough. In languages without spaces it finds any part |
| 63 | On Linux the app gives freed memory back at once and keeps two pools instead of eight per core | It stayed at 768 MB after three files of 15 MB, and had never lost any of it. Now 86 MB |
| 64 | The new look is frozen as it stands at `925d264`, with a second typeface, Instrument Serif, shipped inside the app | The owner approved it on 28 December 2026. Fixes keep it; how it works is in [LOOK.md](LOOK.md) |
| 65 | The light under everything moves in small steps, and rests while the window isn't in use | Moving smoothly it kept a processor busy all the time, also for a window that nobody looked at |
| 66 | A message that can't be sent stays in the chat as “Not sent”, and what was written after it goes on | One file that was too big held up everything after it in that chat, without a word about why. The order can differ then, which is better than silence |
| 67 | Received keys are saved together with the session that opened them, and the app waits when the disk is full | A key can be opened only once. When the disk was full, or the app closed at that moment, the messages it belonged to stayed closed for good |
| 68 | A download that gets nothing for 45 seconds is given up and tried again | On a connection that died without a word, a picture never came until the app started again |
| 69 | New sign-in tokens are saved before they are used, and the app waits when they can't be | The server forgets the old ones as soon as it sees the new. An app that was closed in between, or had a full disk, was refused by the server from then on |
| 70 | A cached file is found by its address, its key and its hash. Older entries move over only after a check against the hash | Profile pictures are fetched unencrypted into the same store, so the address alone isn't enough |
| 71 | Accepting a changed identity accepts the one that was shown, and says so when it changed again | The person checked that one, not a later one |
| 72 | Signing in never makes a new identity. The person does, when they're told that the server shows none | The server may be hiding the real one |
| 73 | A device whose session ended clears itself only when the server says a second time that it's gone for good. Otherwise it closes and asks for the password | It may hold the only copy of older messages |
| 74 | A new password leaves the other devices signed in, unless the person asks for more | They would clear themselves (24) |
| 75 | A new recovery key makes a new backup key as well, and the other approved devices get it in an encrypted message | Whoever saw the old key could go on opening the backup |
| 76 | Turning off app lock and making a new recovery key take the passcode or the password | An unlocked phone in the wrong hand isn't its owner |
| 77 | After the fifth wrong passcode the next try waits, from 30 seconds to 15 minutes. New passcodes have at least six characters | Four digits are guessed quickly. The wait starts anew with the app, so that it needs no clock that can be changed |
| 78 | Blocking someone hides their messages and deletes nothing | The list of who is blocked comes from the server |
| 79 | A stored message goes only when its sender takes it back, or a member with the power to | The device may have the only copy. The server can still write a name on a deletion; deletions inside the encryption are the next step |
| 80 | One event for each encrypted message, remembered on the device | The server could show the same message twice |
| 81 | A reply carries a fingerprint of what it answers | The server picks the message that is shown above a reply when the device doesn't have it |
| 82 | Whether a chat is as it should be is asked again at the moment a message goes out | It can wait for hours, and the server decides who is in a chat |
| 83 | A message disappears after the time that its sender saw above the text box | The chat's setting can change in the same moment, and the server can write it |
| 84 | A ring needs a call that the caller is in, five a minute per person at most, none from someone who is blocked | A phone that rings for nothing gets switched off |
| 85 | Calls merge only when they start within ten seconds, by the server's clock | Members can write any time of their own |
| 86 | The server can mute someone in a call, but only the person switches the microphone or camera on | Otherwise it decides who is heard |
| 87 | Others drop a person's old call key ten seconds after a new one, and each frame plays once | What was said could be played again |
| 88 | Chats and people whose names look alike show their address, and a new name leaves a line in the chat | Everyone can take any name |
| 89 | Names lose invisible and direction characters; a file's name loses folders, drives and names that a system reserves | The name goes into the window for saving |
| 90 | Pictures of more than 64 million points aren't drawn, 16 million for a profile picture. Large ones wait for a tap | A few kilobytes can take gigabytes of memory |
| 91 | Files come by themselves up to 25 MB each and 250 MB a day on phones, 100 MB and 2 GB elsewhere; the rest when someone opens them (51) | Otherwise anyone in a chat could fill the device |
| 92 | Opened files stay in memory up to 256 MB, 32 MB on phones | Chromium writes more than that to the disk, unencrypted |
| 93 | Before a file goes out that may say where it was made and can't be cleaned, the app asks | It used to send it without a word |
| 94 | A link that goes elsewhere than it looks asks first and shows the host | Letters of other alphabets look the same |
| 95 | On Android the screen is shielded while app lock is on, unless the person chooses otherwise | Screenshots keep working for everyone else |
| 96 | Classical backup, sign-in by QR code, dehydrated devices and sharing old keys with new members are refused in the library, not only unused by the app | One changed line shouldn't open them again |
| 97 | libcrux is built without its code for vector units | Only the portable code is the verified part that the app relies on (4) |
| 98 | The server takes no older version by itself, knows the repository by its number, and refuses a version only after two tries | A busy machine isn't a bad version, and an old one brings old mistakes back |
| 99 | When the server's answer gets lost, the app looks what happened before it does anything again: a group, an account and a new password are never asked for twice blindly | On a bad line the first ask often arrived, so a second one makes two groups or finds its own name taken |
| 100 | On Android the app takes changes of text size, display and language itself, and starts afresh when Android gives it a new screen | The page and its engine can't move from one screen into another, and stood still |
| 101 | What someone does in a chat goes to the engine one after the other, and the check of people's keys before a message takes four seconds at most | Side by side, quick messages changed places; and on a line that swallows answers a message showed nowhere for a minute |
| 102 | After a break a message waits up to six seconds until the server has said what happened meanwhile | Whoever joined in that time never got the key, and could never open it. Longer waits would hold up everyone for a server that answers slowly |
| 103 | A server that refuses with 403 to renew the sign-in has ended it for now: the app asks for the password and keeps the chats | Synapse says that about a used-up or expired sign-in, and the app said "Connecting" for ever |
| 104 | Locking and closing end the old copy of the account first, with every request it still waits for, before another copy may open | On a slow line both went on side by side: messages went out twice, and each used up the other's sign-in, so the server asked for the password after an unlock |
| 105 | What someone sends stays saved as a draft until the engine has it | Whoever closed the app right after “Send” found the message neither in the chat nor in the text box. Now and then it can be in both, which is easier to live with |
| 106 | Before a message goes into the queue, the list of who is in the chat gets three seconds, and none for the next half a minute if it didn't come. The queue asks again before the message goes out, with more patience | On a line that swallows answers each message showed nowhere for ten seconds. A call still waits, because nothing asks again there |
| 107 | A file on the device belongs to the first message that named it, by address, key and hash, and goes only when that message is deleted here | Everyone in a chat can name its files again |
| 108 | A new recovery key takes the account's password, also with app lock on (changes 76) | The passcode belongs to one device and can be changed on it |
| 109 | What came without being asked for counts for the day, opened or not. Three tries, then it waits. Small pictures 2 MB, profile pictures 5 MB, one person at most half a day (91) | A message can claim any size, and one person could use up everyone's day |
| 110 | The server says when it was put back from a copy. A device that it knew before that closes and asks for the password (24, 73) | Sign-ins change every five minutes, so a copy knows none, and every device would clear itself |
| 111 | The first changed identity that was told is remembered on the device until it's accepted or verified (71) | The question to the person can take longer than the app stays open |
| 112 | Texts with a link lose signs that turn letters around, and links read left to right (94) | What stands before a link could change how it looks |
| 113 | Five requests to compare pictures an hour per person, none from blocked people | The question covers the whole app |
| 114 | A chat that someone else ended stays, read only, until it's deleted | The device may have the only copy |
| 115 | One message at a time is encrypted for a chat, from the look at its key on | Two at the same moment could use up a key that was good for one |
| 116 | A file that is being sent may take as long as it gets on, and is tried again after two minutes without a step | Before, a big file on a slow line could never arrive, and a dead connection held up a chat for five minutes |
| 117 | A new identity is kept on the device from before the server gets it, until its recovery key is made. If the answer gets lost, the device goes on from there | The server had it, nobody else had its private keys, and the app asked for a recovery key that was never shown |
| 118 | Each try of a message is encrypted anew. After a break, when the news take longer than the message, the server is asked who is in the chat | Someone who had joined meanwhile could never open what was encrypted before |
| 119 | Changes that can't do harm twice, like pinning, renaming or deleting, are tried three times within a few seconds before the app says that they failed | Most breaks are over in a moment |
| 120 | After a sleep, in a new network, or back on the screen after twenty seconds, the app opens new connections instead of trusting the old ones | A connection can die without a word, and new messages waited until it was given up |
| 121 | A chat that someone deletes on one device goes from their other devices too, also when those were away for long (114 is about chats that someone else ended) | The app says so when it asks. The server tells only devices that listen at that moment, so the others kept a chat in which nothing loads |
| 122 | Who someone is gets signed twice, with Ed25519 and ML-DSA-65, and both must be right: identities, devices, one-time keys, the start of a session (DESIGN 8a) | Whoever breaks one of the two is still kept out. Messages in a group stay with Ed25519 alone: a forger would need the group's key and the server as well, and each message would grow by 6 KB |
| 123 | The ML-DSA keys are made from the seeds of the Ed25519 keys | Nothing new to store, back up or hand over, and the recovery key stays as it is |
| 124 | A device's certificate is one more entry in the signatures of its own keys | The only place that an ordinary Synapse keeps for accounts that are there already, without a password or a new identity |
| 125 | New contacts need a certificate from the first day. People who were there before go on without one, and their chat says so, until older apps are shut out by hand | Otherwise a server could strip it at the first meeting. A date in the code would trust clocks |
| 126 | A certificate that was checked once still counts for the same keys when the server stops showing it | A server could end chats that way, and gain nothing else by it |
| 127 | The pictures that people compare depend on all keys, so both apps have to be new. "Checked" also needs a note that one's own device sealed | As in Matrix, both could be forged by someone who breaks X25519 or Ed25519 |
| 128 | A comparison from before carries over, and the page about the person offers a new one | The identity that was compared has signed the new keys. If all checks were gone at once, everyone would learn to ignore that |
| 129 | Olm sessions from before may bring room keys for one more day after the other device began to sign | What was on its way isn't sent again. Without an end the server could keep them open |
| 130 | Messages from devices that the server hasn't shown yet wait closed: 100 for a person, 1,000 in all, 30 days | They come only once, often before the device's keys |
| 131 | Each step of comparing pictures is tried again for up to a minute, and a check that can't go on ends on both sides | One lost answer left one person waiting, and told the other that it worked |
| 132 | Whether a chat stays at its end is known the moment someone scrolls, not after the next drawing | On a slow device everyone who scrolled up in a long chat was thrown back to the end |
| 133 | A chat that the server knows nothing about any more stays on the device when the server was put back from a copy within the last 40 days | It would be the only copy left, see 110 |
| 134 | The app hangs up wherever a chat says that this device is in a call and it isn't | The server's own goodbye can get lost, and then everyone sees a call for hours |
| 135 | A chat goes from someone's other devices only when the device that deleted it says so, encrypted. When only the server says that they aren't in it any more, it stays, read only (in place of 133, and how 121 works) | A device may have the only copy, and the server could take it away at will. A chat that an older app deletes stays on the others as one that is over |
| 136 | Deleting a chat also deletes its files and its words in the search | The app says that it goes from the devices |
| 137 | The app's window shows no page but its own | What the engine says goes to whatever page is there |
| 138 | On an iPhone a plain cover lies over the app while it's in the background | The system keeps a picture of the screen for the list of open apps |
| 139 | Whoever deletes a message signs that, with the Ed25519 key that all their approved devices have (DESIGN 8b). A message says inside the encryption that its deletion will be signed, and without it the message stays, whoever else asks (goes further than 79) | The server could delete any message in its sender's name, and the device may have the only copy. While someone still has an older app on another device, their messages don't say it, or that app couldn't delete them |
| 140 | An invitation to a chat that this device already has messages of doesn't replace them. Whoever declines it keeps them, read only | The server can send an invitation for any chat |
| 141 | Calls and disappearing messages go by the server's clock when the one here is more than five seconds off, and by the last known difference without a connection. A difference of more than 26 hours isn't believed | With a clock that is a minute ahead a phone never rang, and with the wrong time zone disappearing messages were gone before anyone read them. The server writes the time of each message anyway; how long a message is kept after it arrived still goes by the clock here |
| 142 | When what was received can't be stored, what is shown goes back to what is stored, and the server is asked for it again, after a pause that grows to five seconds | A disk that was full for a moment stopped all later messages until the app was started again |
| 143 | A message that can't be opened has its key looked for in the backup after 4 seconds, a minute, 5 minutes and half an hour, for at most 300 messages | A new device gets what was in the backup when it signed in, and keys that another device brought there a moment later were never asked for |
| 144 | What a full disk stops is tried again by itself: sending a message, and writing its words for the search | Nobody has to look at a message for that, and what was missing in the search stayed missing for ever |
| 145 | When two people call each other at the same moment, both go into the older call, also when they learn of it while still connecting. Giving up one's own ring for that doesn't end the other's call | Both heard it ring, and then the call ended for both |
| 146 | The iPhone test runs four times a day on the newest version instead of with every push, and asks for a Mac until it gets one. Intel Macs are left out | GitHub gives up after 15 minutes without a free Mac, so nearly every push ended as a failure without a test. On an Intel Mac the test never ended in time |
| 147 | What isn't tested yet goes to a branch under `try/` first, where all checks run | A mistake shows there, and not on `main` |
| 148 | Of a deletion that can't be checked yet, a device keeps only what it needs to look again, and with too many, whoever has the most loses their oldest | How much a device keeps isn't for the server or one person to choose |
| 149 | Everything that the app keeps in its databases is encrypted, also the small values that the Matrix library kept as they were. An older folder is converted and cleaned when it's opened | Among them was the key of the message backup |
| 150 | What is deleted goes from the search index at once, from the databases' pages, and within a minute from their logs | In a chat where nobody writes any more, deleted words stayed in the index for good |
| 151 | A quote is filled in from what the device has, and says "Not loaded" until then. A tap on it loads page after page until the message is there. The server is never asked for that one message | The question would tell it who answers what |
| 152 | A message is filled up to the next 256 bytes before it's encrypted, a long one to the next eighth of its size. Older apps ignore the filling | The server sees the length, and a yes is shorter than most answers |
| 153 | All memory of the engine is emptied when it's given back | Copies of keys and messages stayed there long after the app was locked |
| 154 | A message whose key gets here after it counts as new for a day: its files come by themselves, and its time is noted | Nobody was told of such a message, so its files stayed away and its end was missed until someone opened the chat |
| 155 | After a long time away the app fetches by itself what came meanwhile, for each chat back to the last message that was read, at most 600 messages | The server shows only the newest message of each chat then. The list said that one message was new, or none, and the others weren't there without a connection |
| 156 | At each start the device looks whether the server has its identity and its approval by it, and sends the same ones again if not | The app can end, or lose the connection, while an account is made. It said "ready" then, and nobody could read what it sent |
| 157 | A new device sets up the backup before it's approved, and a new recovery key isn't made as long as the server has a backup that this device can't open, unless the owner says that the old key is lost | After the approval nobody asks for the recovery key again. The older messages stayed closed, and a new key would have locked them away for good |
| 158 | A deletion by hand is written down before the first request and goes on after a restart | Each edit takes a request of its own. The newest words of a message that everyone sees as deleted could stay on the server |
| 159 | In a busy chat, a hole in the stored messages is dropped without asking the server when one answer has already covered it | Each sync leaves a hole there. The app asked about every one of them, up to twenty times for the same messages, and the last answers moved newer messages above older ones |
| 160 | What a message brings along, its files and its end, follows from its being stored, however it came: as news, with older history, or with a key that came later. The same goes for deletions | It used to follow only from news, so after an absence files stayed away, and those of deleted messages stayed here |
| 161 | When a message is over, each device empties its own copy at the moment that it wrote down when the message came, before it asks the server for anything | The server says what time it is and passes deletions on, so it could show messages again and keep their words on the device |
| 162 | In a call, what a device last said about itself holds until that device says something else | Everyone in a chat may write call entries, and could take others out with them |
| 163 | What a message brings along, its files and its end, follows from its being stored, however it came: as news, with older history, or with a key that came later. The same goes for deletions | It used to follow only from news, so after an absence files stayed away, and those of deleted messages stayed here |
| 164 | When a message is over, each device empties its own copy at the moment that it wrote down when the message came, before it asks the server for anything | The server says what time it is and passes deletions on, so it could show messages again and keep their words on the device |
| 165 | In a call, what a device last said about itself holds until that device says something else | Everyone in a chat may write call entries, and could take others out with them |
| 166 | What a message brings along, its files and its end, follows from its being stored, however it came: as news, with older history, or with a key that came later. The same goes for deletions | It used to follow only from news, so after an absence files stayed away, and those of deleted messages stayed here |
| 167 | When a message is over, each device empties its own copy at the moment that it wrote down when the message came, before it asks the server for anything | The server says what time it is and passes deletions on, so it could show messages again and keep their words on the device |
| 168 | In a call, what a device last said about itself holds until that device says something else | Everyone in a chat may write call entries, and could take others out with them |
| 169 | What a message brings along, its files and its end, follows from its being stored, however it came: as news, with older history, or with a key that came later. The same goes for deletions | It used to follow only from news, so after an absence files stayed away, and those of deleted messages stayed here |
| 170 | When a message is over, each device empties its own copy at the moment that it wrote down when the message came, before it asks the server for anything | The server says what time it is and passes deletions on, so it could show messages again and keep their words on the device |
| 171 | In a call, what a device last said about itself holds until that device says something else | Everyone in a chat may write call entries, and could take others out with them |
| 172 | After signing in again, a device writes over new sessions and with new group keys | Its folder may have been put back from a copy. Then nobody could open what it wrote, and one key would have been used twice |
| 173 | What a message brings along, its files and its end, follows from its being stored, however it came: as news, with older history, or with a key that came later. The same goes for deletions | It used to follow only from news, so after an absence files stayed away, and those of deleted messages stayed here |
| 174 | When a message is over, each device empties its own copy at the moment that it wrote down when the message came, before it asks the server for anything | The server says what time it is and passes deletions on, so it could show messages again and keep their words on the device |
| 175 | In a call, what a device last said about itself holds until that device says something else | Everyone in a chat may write call entries, and could take others out with them |
| 176 | After signing in again, a device writes over new sessions and with new group keys | Its folder may have been put back from a copy. Then nobody could open what it wrote, and one key would have been used twice |
| 177 | Before events are stored, the device notes their chat, and strikes it off when it has done what follows from them. At the start it goes through what is still noted | The app can end at any moment. Files of that moment never came or never went, and an ended message could stay |
| 178 | What is over by this device's clock is hidden at once, but emptied only when the server's clock says so too, or a day later | What is emptied can't be brought back, and a clock can be wrong for a moment. A server that lies about the time gains a day at most |
| 179 | Whoever is in a call writes their entry again when someone else wrote over it | Those who come later go by the server's list |
| 180 | A new recovery key counts when the user shows that they have it, and the engine keeps that in mind | It used to be a note of the interface, which was lost when the app ended within seconds |
| 181 | Only one program at a time opens the app's folder | Two would use one key for two messages |
