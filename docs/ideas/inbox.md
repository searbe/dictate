---
kind: inbox
---

# Ideas inbox

Ideas and requirements before anyone designs them, in the words they were given. One bullet per idea, with a
bold lead. Questions wait under "Open questions" until the idea is picked up. When an idea is built or dropped,
delete it here; git keeps the history.

## Remote machines (parked 7 December 2026)

- **Use remote machines when they're available.** "I've been thinking that I should be able to utilize remote
  machines when they're available. I've got a Mac mini with 32 gigs of unified memory. That's probably gonna be
  faster than my CPU, right? It's got an M6 processor in it."
- **The A6000 only if it's already on.** "I've got an A6000 in an inference server, but I've got that set to Wake
  On LAN and I don't really want to introduce a Wake On LAN delay because this thing is bloody sad to boot due to
  its massive ECC memory. But if that happens to be online, we could delegate out to that as well." It "does have
  a Qwen model, though it's not online reliably yet".
- **The Mac mini gives its memory back for builds.** "It's always on. I need to reserve memory for builds when
  they are demanded but often it is sitting there doing nothing. Can we drop memory as soon as a GitHub Action
  comes in for it?"
- **Not plain HTTP.** "I don't want it to be plain HTTP. I do use Tailscale already but not all machines are on
  the TS network; I have my NAS on TS and routing things as appropriate."

### Open questions

- This desktop isn't on Tailscale. Reach the machines through an SSH tunnel that Dictate opens when it needs one,
  or put this desktop on Tailscale?
