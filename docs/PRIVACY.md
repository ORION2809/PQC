# Privacy: what Nacre Chat's servers can see, and what they can't

The chat server can't read messages or files, and the media server can't hear or watch calls. They do see who talks to
whom, when and how much, and the names of people and chats. Below is the whole list, taken from the code. In plainer words,
and compared with ordinary Matrix: [what can a Matrix chat server see?](https://orion2809.github.io/PQC/what-a-chat-server-sees/)

This describes what the code does. It isn't a privacy policy: whoever runs the servers has to write one,
with their name, place and contact, and have it checked. The app stores ask for it too.

A server that somebody has taken over can do two more things. It can say that a device is signed out, and that
device then deletes its chats, as if it had been lost. And it sees the password while a person signs in or types it to confirm something, as with any service that asks for one. With it alone nobody reads messages. But whoever has it can start over in
that person's name and sign out their devices, and these then delete their chats. A new
device needs the approval of another one or the recovery key for that. So the password should be one that is used
nowhere else, and never the same as the recovery key.

## On the device

All chats with their pictures and files, keys and settings. This is where the history lives. Everything but the theme and similar settings is
encrypted with a secret from the system's own key storage. Signing out deletes it. Removing the app from a computer doesn't:
whoever installs it there again finds the chats open, so sign out first. On a phone, removing the app deletes them.
The address of the server, which microphone, camera and speaker were chosen, and where the window stood aren't encrypted either.
Whoever can read the disk without that secret still sees when the app was used, how many and how large the pictures and
files are, and how often somebody tried a wrong passcode. What was deleted is gone from the files for whoever has the secret, too, but
the encrypted bytes can stay in parts of the disk that nothing uses any more. The encrypted part also keeps the names of
people whom this device has ever met in a chat, and which chats were once muted or archived, until the person signs out.
A copy of the app's folder that a backup program made before that can still be opened on the same computer, by whoever
uses the same account of the system there, unless app lock was on. When app lock is switched on, or the passcode is changed, that secret is made anew. Once the app
has been opened again after a start an hour or more later, an older copy of the folder doesn't open what is here now. It still does if it holds the system's key storage from then, too.

There is one exception. While somebody looks at, saves or forwards a large picture, video or file on an Android phone, from about 40 MB on, the
part of the system that shows the page can write it to the app's own folder unencrypted. Other apps can't read
that folder, and the file goes when it's closed, or a little later.

Notifications only say that there's something new. Whoever lets them show names and messages gives these
words to the system. Windows and macOS keep them until they're cleared there, also when the message is
deleted or the person signs out. On Linux and on phones the app takes them back while it runs, also when it's locked. On a phone they stay
when the app is closed by hand or by the system, until it's opened again.
An Android phone whose owner has switched on the notification history keeps them there for a day all the same.

Pictures of people and groups that this device has shown stay on it, encrypted, until the person signs out, also when the chat
with them is deleted.

Before a photo or a film goes out, the app takes away what a camera wrote into it, like the place, or asks. It doesn't look into
other files: a document can name its author, and a song or a recording that isn't an MP4 where it's from.

## On the chat server

Encrypted: messages, files, reactions, who answers what, the history backup and the keys of a call.

Readable: account names, display names and profile pictures, a hash of the password, who is in which
chat with which role and who let them in, that an admin is about to leave, chat names, descriptions and pictures, how long messages last in a chat, read marks
(with read receipts turned off, the server still has them and the people in the chat don't),
who is writing in which chat at the moment (also with read receipts turned off, and the people in the chat see it too), about how large each file is
and that it's a picture or a film, who opens a very large one and when, which chat somebody has open,
when, how much, about how long each message is and from which of their devices someone sends, who deleted something and when (and with a message, which earlier ones were changes of it; in a chat with disappearing messages also which were reactions), who calls whom and when, who compared emoji
with whom and how it ended, and IP addresses for as long as the server's settings say. Also each person's own lists: whom they
blocked, or had blocked once, and when, which chats are for two and with whom, which they muted, pinned, archived or marked unread,
whether they switched read receipts off, and what they type to find a person. The server can't mute or block anybody in someone's name: these lists are signed. But it
could say that a message was read on another device, and then this one shows no notification for it. In the same way it could
say that somebody has read what it never gave them: “Read” is the server's word, and only an answer proves more. So is whether a call was missed, and how long it took. And for each device its kind of system, when it signed in, whether it was approved, when it was used last, and with which other
devices it exchanged keys.

The names of someone's devices can be read by everyone with an account on the same server. From the keys that such a device gives out, they can
also find out about when it was last connected. Who has an invite code, or tries
one name after the other for long enough, can find out which names are taken.

### How long it stays there

A server set up with [hosting/](../hosting) deletes messages and files 30 days after they were sent,
whether everyone has them or not. The devices keep theirs until they're signed out, except for files that nobody opened in that time, if they're large or very many came at once. What somebody deletes, or what
disappears, goes from the devices once the app runs there with a connection. One that is away for longer than these 30 days can
keep a message that somebody else deleted. Its locked text goes from the server about a day later, once the device that
wrote it has been online, and after the 30 days at the latest, as a locked file does. The nightly copies of the database are two
days old at most, and the one from before an update three days. Keys that waited, locked, for a device that was away
stay a day or two longer than messages. So after 36 days nothing that anyone sent is left on the server. Whoever runs it is told to bring copies
to another computer, and nobody but them knows how long these stay there. If no new copy can be made, because the disk
is full for example, the newest one stays until there is one, and two weeks at most.

Who was in which call and when, and the names, descriptions and pictures that a chat had before, go with
the messages of that time.

When somebody deletes their account, the server keeps its address, since when it was there and its public keys, so that nobody else gets
the address. Their name stays in the groups they were in until these go.

What stays until the account or the chat goes: who is and was in which chat,
a chat's name, description and picture, when each device was last in a call there, how far each
person has read, when the newest message of a chat was sent and
by whom (without what it said), and in each account one sealed note for every person whose keys a device has
seen, without their name. The sealed keys of messages go some days after the messages, once one of the
person's devices that has these messages is online for a while. Others stay, and open nothing any more.
IP addresses go after a week, also the last one of a device that isn't used any more. Error messages of the
services, which can name a person or an address, go after two weeks.

So the honest promise is "we can't read your messages or hear your calls, and we don't keep them",
not "we store nothing about you".

## On the media server

Encrypted sound and pictures, IP addresses, times, and who takes part, by their chat address.
It sees who is muted, when a camera is on and when a screen is shared, but not who speaks when. It also sees from which
of their devices someone takes part, whose picture they have in view and about how large, the kind of system with its
version (on Android the model of the phone, too), the kind of connection, and perhaps the address of the device in its own network.
The server's front door, which passes this on, can also see the languages that are set on the device.
It learns a hash in place of the chat's name.

## On the network

Whoever runs the Wi-Fi or the line sees the server's name, when the app is connected, how much goes back and forth, and
when there is a call and for how long. Somebody who watches the lines of two people can see from that who calls
whom, and with messages guess it. They see neither accounts nor chats. That doesn't hold where something on the way opens
the connection with a certificate that somebody put on the device, as some companies and virus scanners do. The app
doesn't connect there before it has asked. Whoever says yes lets them see what the server sees, and the password. Only the
connection of a call goes by what the system accepts, so there they can learn who is in it, and nothing of what is said. The name of the server is looked up as for every website. Under a free
name of sslip.io, that service can learn that somebody looked for it. Whoever runs that service, or the line to the
server, could also get a certificate in the server's name and stand in between. They'd see what the server sees and no
message. A name of one's own with a CAA record makes that much harder, see [HOSTING.md](HOSTING.md).

The app connects by itself and ignores the proxy in a computer's settings. It uses one that somebody has named in the variable
`HTTPS_PROXY`, and calls can go by the one in the settings. Only a VPN for the whole device hides the
server's name from the network.

## Not there at all

No analytics, no advertising, no crash reports to anyone, no upload of contacts, no phone number, no
e-mail address, no other companies' servers that the app would speak to. Fonts and pictures come with the app. The system itself
can ask whoever issued the server's certificate whether it still holds, as it does for every website.

If the app crashes, the system may write a report of its own. Its settings say who gets that.
