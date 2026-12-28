# How Nacre looks, and why

Status: frozen on 28 December 2026, as it stands at commit `925d264`. Fixes may change what the app does, not how it looks. The rules below live in one file,
[`app/ui/src/app.css`](../app/ui/src/app.css); everything else follows its tokens.

## One idea

Nacre is the layer inside a shell, laid down one sheet at a time. The interface keeps to that:
calm sea-glass surfaces, one deep teal, and mother-of-pearl kept for what is protected.

| Means | Looks like | Where |
|---|---|---|
| Protected | A pearl sheen (`--pearl`) | The hairline over the app, an invitation, the card at the beginning of a chat, a verified contact's ring, the person in a voice call, the recovery key, the seven pictures, the "encrypted end to end" chip |
| Yours | Deep teal gradient (`--own`) with a light that passes over it under the pointer | Your own messages, the main button, the send button |
| Old or not checked | Steel grey (`--steel`) | Deleted and unreadable messages, a chat that isn't encrypted, a muted chat's badge |
| Trouble | Amber for "look at this", red for "this failed" | A changed identity, being offline, a message that wasn't sent |

## Type

- **Instrument Serif** for the big words: the start screens, the beginning of a chat, empty states,
  a contact's name in the details, the protection summary. An italic marks the half of a sentence
  that matters ("built to *stay private*").
- **Schibsted Grotesk** for everything one reads quickly: messages, names, settings, buttons.
- Times and counts use tabular figures so that columns don't wobble.
- Both faces ship inside the app. No font is fetched from anywhere.

## Surfaces

- A faint iridescence lies under everything (`body::before`), like light on the inside of a shell.
  The list of chats, the chat's header, menus and the details pane are glass over it
  (`--glass` with a blur). Dialogs and the start panel are solid, so that text always has a
  background that contrast checkers can measure.
- Dark is not a filter over light: both palettes are written out, and the sheen stays the same.
- Radii come in four sizes (`--r-s` to `--r-xl`), shadows in three. Nothing else is invented inline.

## Motion

- Two curves: `--ease` for things that settle, `--spring` for things that answer a touch.
- Messages and rows arrive with a short fade and lift; dialogs rise and scale from 97%; menus pop;
  reactions and the send button spring in; the shell on the start screen breathes.
- `prefers-reduced-motion` stops every animation and transition, and the interface test checks that
  nothing moves for longer than 10 ms when it's on.

## Looking at it without a server

    cd app/ui && npm run dev          # then open http://127.0.0.1:5173/?demo

`demo.ts` is a stand-in engine with made-up people. `?demo=welcome|recovery|approve|locked|empty|offline|changed|typing|verify|incoming|call`
picks a scene, `&open=tomas` opens a chat, `&group` and `&small` change the call. It exists only in
development builds; `import.meta.env.DEV` guards the import, so a production bundle carries none of it.

    node tests/ui/looks.mjs <folder>  # a picture of every screen, light and dark, phone and desktop

## What the tests hold on to

Class names, roles, labels and `data-testid`s are a contract with `tests/ui` and `tests/users`:
`.bubble`, `.meta`, `.chat-row`, `.conversation-title`, `.composer textarea`, `.details`, `.settings .row`,
`.menu`, `.emoji-picker`, `.start h1`, the button names, and so on. The remodel changed how they look,
not what they are called.
