# Identity

Typic is a quiet agent for people who are already working.

## Name

**Typic**, capitalized in prose, lowercase in the wordmark. One word, no suffix: not “Typic AI”
and not “Typic Agent”. The name is typographic — type, a tool you type into — and it is not an
acronym.

## One line

**Less harness, more work.**

Descriptor: **A quiet AI coding agent for your terminal.**

The sentence to keep in mind is the one in [`../CLAUDE.md`](../CLAUDE.md): an agent harness
exists to facilitate useful work, not to compete with it.

## Mark

```text
typic▌
```

The wordmark is lowercase, followed by a block cursor. The cursor is the only graphic gesture:
it means the prompt is ready. Keep the cursor attached to the name; it is not a separate icon
that floats beside it.

For square spaces — favicon, avatar, social icon — the compact mark is a prompt chevron and
the cursor:

```text
›▌
```

It echoes the `›` at the start of the message box and means the same thing: ready. Do not turn
the wordmark into a letter icon; an isolated `t` reads as a cross. The favicon uses the compact
mark on an ink tile ([`../assets/favicon.svg`](../assets/favicon.svg)).

- Keep the wordmark on one line; keep the compact mark on one line.
- Clear space: one cursor width on every side.
- Minimum width: 64 px for the full wordmark; 16 px for the compact mark.
- Do not add a gradient, shadow, outline, or another symbol.
- Do not set the wordmark in title case or all caps.

## Colour

| Token | Dark | Light | Means |
|---|---|---|---|
| ink | `#161616` | — | dark background |
| paper | — | `#FBFBFA` | light background |
| text | `#ECECEC` | `#1C1C1E` | primary text |
| teal | `#4EB0A0` | `#0F766E` | the active thing, the cursor, what you wrote |
| amber | `#E0A138` | `#9A5B00` | something is waiting on you |
| red | `#E06352` | `#B42318` | something broke |
| grey | `#8B8D91` | `#5F6368` | everything else |

Colour is state, not decoration. If nothing is active, nothing is teal. Teal and amber are not
a palette; they mean different things, and a screen that shows both is saying two things.

Nothing paints a full background in the terminal. The interface reads on dark and light
terminal themes alike.

## Type

Monospace carries the identity: the wordmark, commands, paths, numbers, and the terminal
interface. The browser may set prose in the system sans stack, but code, paths and figures stay
monospace. Commands are lowercase; prose is sentence case.

## Voice

Quiet, exact, concrete. Write like a careful colleague who is already busy.

- Say what happened and what to do next: “Typic has stopped. Your chats are saved.”
- Prefer verbs and nouns to adjectives: “asks before it changes a file”, not “safe and secure”.
- Use the second person for the reader and the third person for Typic.
- No exclamation marks, no “magic”, no “supercharge”, no emoji.
- Do not anthropomorphise. Typic does not think, feel, want or apologise; it reads, runs, asks
  and stops.
- Numbers are exact. Estimates carry a `~`.

Good:

> Commands need bubblewrap on Linux. Without it, Typic still reads and changes files, but it
> does not run commands.

Avoid:

> 🚀 Supercharge your workflow with our blazing-fast AI assistant!

## Assets

| File | Use |
|---|---|
| [`../assets/banner-dark.svg`](../assets/banner-dark.svg) | README banner, dark |
| [`../assets/banner-light.svg`](../assets/banner-light.svg) | README banner, light |
| [`../assets/social-preview.svg`](../assets/social-preview.svg) | social card source |
| [`../assets/social-preview.png`](../assets/social-preview.png) | GitHub social preview (1280×640) |
| [`../assets/favicon.svg`](../assets/favicon.svg) | compact mark; favicon source, inlined by the web UI |

The social preview is uploaded in the repository’s **Settings → Social preview**; GitHub has no
API for it.
