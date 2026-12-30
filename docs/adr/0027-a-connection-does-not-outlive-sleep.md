# ADR 0027: A connection does not outlive sleep

- Status: accepted
- Date: 2026-12-30

## Context

A device goes to sleep with connections open: a laptop's lid, a phone in a
pocket. The other side, or a router on the way, forgets them; the device wakes
and knows nothing of it. `Instant` - which Rust's timers, the HTTP client's
connection pool and ADR 0019's stall watch go by - stands still in sleep on
Android, Linux, macOS and iOS. So:

- the pool takes a connection from last night for one used a second ago, and
  the first request after waking goes into it and says nothing for 30 seconds;
- a request that slept along has the rest of its 30 seconds still to go.

0.14 left this to the app: the guide told it to build a new `Relay` on return
to the foreground. An app that did not read that far waited half a minute at
the one moment a person looks at the screen.

## Decision

- **The system says how long it slept.** Beside the clock that stops there is
  one that does not: `CLOCK_BOOTTIME` on Linux and Android,
  `CLOCK_MONOTONIC_RAW` on Apple's systems, the tick count on Windows. The
  difference is the time asleep, and what matters is only what it grew by.
- **A connection from before a sleep is not used.** Every request asks, and
  after a sleep of a second or more it goes through a new HTTP client, with a
  pool of its own. What is still under way on the old one ends there.
- **Silence is counted through sleep.** A request looks once a second. One
  that has been still for longer than it was allowed, the sleep included, is
  given up on - a second later than it is seen, so that what arrived as the
  device woke is taken.
- **The same for every transport, and nothing to set.** Relay, bucket and share
  send through one place.

## Alternatives considered

- **Comparing the wall clock with `Instant`.** One comparison on every
  system. But the wall clock is set: by a person, and by the network as a phone
  wakes. Every such step would pass for a sleep, and a step back would hide one.
- **Asking the app to say it is back.** A call that is forgotten is what 0.14
  had.
- **No pool at all**, a connection per request. TLS to a relay is two round
  trips, and a first sync is thousands of requests.
- **Closing connections that sat idle for a few seconds.** Shorter than any
  sleep worth the name, it is also shorter than the pauses of an app in use.

## Consequences

- The first request after a sleep pays for a handshake, also when the old
  connection would have worked.
- A request under way wakes the process once a second while nothing arrives. It
  does not wake the device.
- On a system efema does not know the clocks of, a device is taken for one that
  never sleeps, which is what 0.14 did everywhere.
- Shown with the clocks replaced, against a real relay behind lacodda-tear. No
  test puts a machine to sleep.
