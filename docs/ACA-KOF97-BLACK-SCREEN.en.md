# Appendix: why the ACA build of KOF '97 "cannot enter the game / black screen" — root cause and log

> This records the **other** technical route (porting the Switch ACA NEOGEO build to macOS, code in
> `games/kof/`), not the Rust board in this repository. It is kept here because it explains *why* writing a
> board from scratch was worth doing, and because it is a reusable **black-screen debugging method**. Every
> conclusion below has log or register evidence. The Chinese original is
> [`ACA-KOF97-BLACK-SCREEN.md`](ACA-KOF97-BLACK-SCREEN.md).

## 1. One-line answer

**Nothing was wrong with rendering, and it was not hung: when the ACA front end starts the game it performs an
online login and fades the picture to black. Offline the login can never succeed, so the fade never comes
back — the player sees a solid black window.**

## 2. How it was observed (three rules, all necessary)

1. **Do not use `TOTK_PRESENT_SKIP=1` to test '97.** In that mode the host's `mtl_present_wait` is an
   unbounded `pthread_cond_wait`, so the main thread deadlocks in `nvnQueueFinish`. It looks like "one SNK
   logo frame and then nothing", but the host caused it. Use
   `TOTK_ASSUME_FOCUS=1 TOTK_WINDOW_FLOATING=1` to present for real.
2. **Judge "black" from the window (`wshot`), not from the game drawable (`shot`).** `shot` reads the game's
   own colour target and bypasses the front end's fade compositing, so it looks perfectly fine.
3. **"Really hung or not" comes from a `threads` dump**: `nsvc` not increasing plus `last_svc` naming the
   syscall.

## 3. Evidence

### 3.1 Window brightness: max channel 3/255

After pressing `+` (keycode **24**, `=` or keypad `+`; note that the comment in `runtime/input.c` claiming
"Return=36 is Plus" is wrong — Return has no mapping), a pixel histogram of the window gives:

```
13 s, window 1962×1384: max channel = 3 / 255
```

Stretching that image linearly reveals the menu: `RANKING MODE` / `HI SCORE MODE` / `CLEAR MODE` /
`2 PLAYER HI SCORE MODE` / `2 COIN 1 CREDIT`. **The UI is drawn — it is just at brightness ≈ 0.**

### 3.2 The login flow (the guest's own strings)

These strings exist in the `main` module and appear in the log in this order:

```
Initializing socket.
[totk-ipc] opened service bsd:u          <- the socket service is opened
Connecting to the network...
Network is ready.
Game Server Login
Logging in to Game Server...
LOGIN INFO GameServerId:0x2e8ba600 AccessKey:21e82136
Network Service Account ID: 0000000100000001
Login failed.
End.
Finalizing socket.
```

KOF '98 has **no such sequence** when entering a game, which is why '98 works.

### 3.3 The other dead end: reporting the network as unavailable

With every network answer set to "unavailable", the guest prints:

```
net init failed...
Leaving application...      <- the main loop ends and the picture freezes
```

So this build has only two paths: **log in (needs a server)** or **quit**. There is no "continue offline".

## 4. Real gaps the investigation closed (host side)

Three symbols had **never been bound**. An unbound HLE symbol does not fail loudly; it silently falls back to
the SDK's own implementation, which talks to a service we do not provide and then fails for no visible reason:

| Symbol | Symptom |
|---|---|
| `nn::nifm::HandleNetworkRequestResult` | the old stub spelled it `...ErrorResult`, so the real one ran in the SDK |
| `nn::nifm::SetLocalNetworkMode` | not implemented |
| `nn::account::IsNetworkServiceAccountAvailable` | not implemented (it decides whether `GetNetworkServiceAccountId` works) |

With those bound, plus two switches:

```sh
TOTK_NET_AVAILABLE=1     # report the network as connected
TOTK_ACCOUNT_ON=1        # report a network account, with a fixed local id 0000000100000001
```

`Leaving application` disappears and the flow reaches `Login failed. / End.` cleanly — but the login still
fails, so the fade still stays black.

## 5. Two failed attempts (so nobody repeats them)

The last step of the login chain is
`nn::account::EnsureNetworkServiceAccountIdTokenCacheAsync(AsyncContext*, UserHandle const&)`.

| Attempt | Result |
|---|---|
| return 0 without touching `AsyncContext` | guest **data abort**: `esr=0x92000006` (translation fault), `pc=sdk+0xbd9a8` |
| fill the context with an `{u32 revent, u32 wevent}` event-handle pair and signal it | same crash; the handles are visible in the registers, so the layout is something else |

The layout of `nn::account::AsyncContext` in the 4.5.0 SDK is unknown here. Both attempts were reverted and the
honest "unavailable" answer stands.

## 6. Next steps (two routes)

1. **Skip the login inside the guest** (cheapest). This was progressed to an exact address:
   `0x4384 bl #0x47b0` is the login call (`w2 = 0x2e8ba600` is the GameServerId seen in the log, `w4 = 30000`
   the timeout), and `0x4388 cbz x0, #0x4570` is the decision — note that `0x4570` loads `"Login failed."`, so
   **`x0 == 0` means failure** and success is the fall-through that returns through `0x4738`. The project
   already has a patch mechanism (`patches/<slug>.tsv` with `offset new orig`, applied when `BY3_PATCHES=<slug>`
   is set, and it refuses to patch if the original bytes differ — so a wrong build cannot be mispatched).
2. **Build the network stack for real**: `bsd` sockets + TLS + the account `AsyncContext`, plus a fake game
   server. Much more work, and it has to maintain a protocol.

## 7. For the record: '97's display path was fine

In the same session, `shot` (the game drawable) shows the ACA menu, the SNK logo and the mode select screen,
and audio went from `rms 0.0000` to `rms 0.0214 peak 0.2423`. So the black picture was **the front end's fade
plus a failed login**, not the renderer.

## 8. Contrast: why the Rust board (this repository) does not have this problem

The Rust board runs an MVS **from the BIOS**, with no ACA front end, so there is no login, no fade and no
applet life cycle. KOF '97 here goes BIOS → attract → coin + start → `MODE SELECT`.

That is the division of labour between the two routes: **route A aims at "playable soon", route B at
"readable and verifiable"**. This appendix exists so that the next person facing a "black screen" first asks:
is it the chain, the fade, or genuinely nothing drawn?
