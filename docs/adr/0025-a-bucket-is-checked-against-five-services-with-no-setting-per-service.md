# ADR 0025: A bucket is checked against five services, and their differences are taken one way, with no setting per service

- Status: accepted
- Date: 2026-12-02

## Context

A stream in a bucket (ADR 0020) holds its order by a promise of the
service: `PUT` with `If-None-Match: *` creates an object only if there is
none. Until now the bucket's tests ran against MinIO alone. "Speaks S3"
covers services that differ in what they answer, what they refuse and how,
and some take the header and ignore it. The probe guards against the last
before anything is written, and nothing guarded against the rest: a
difference in a refusal or a listing would first show on someone's devices.

Run against the services that can be started in CI - SeaweedFS, RustFS,
Versity's gateway and Garage, besides MinIO - the same tests found:

- Garage, as of 2.6, ignores the condition: it writes over an object that is
  there.
- Garage answers a wrong secret, and SeaweedFS a bucket that is not there,
  with `403 AccessDenied` - the answer to a write the credentials may not
  make. The probe took both for credentials that only read: a device opened,
  read nothing and wrote nothing, and said nothing was wrong.
- RustFS refuses a session token it does not take with `400 InvalidRequest`,
  not with S3's codes for a token, so credentials that ran out were not
  replaced.
- RustFS lists an object that is being written as its key with a `/` at the
  end; a batch sent from several devices at once stopped on its own offer.

## Decision

1. **CI runs the bucket's tests and the first sync of 5080 files against
   each of the five, on every push**, in their newest releases, by one job
   with a matrix of services. A composite action starts the service and
   says what it can - its temporary credentials, if it has an STS, and
   whether it keeps the condition - in the tests' environment. The tests
   are the same for all; only what a service cannot do is left out.
2. **A service that ignores the condition is checked to be refused**: no
   stream, no batch, no first sync - and the reason said. The tests that
   need the condition do not run there.
3. **Each difference is taken one way for every service, with no setting
   of which service it is.**
   - A write refused as not allowed is credentials that only read only if
     the same credentials read the probe; otherwise the refusal of the read
     is the answer.
   - A request that carried a session token and is refused as not valid -
     `400 InvalidRequest`, or a bare `400` to a `HEAD` - is a refusal of the
     credentials, replaced and sent once more like any other. Every request
     efema sends is valid on every service checked, so what is not valid in
     one is its token.
   - A listing that shows a key ending with `/` - no key efema writes - is
     read again after a pause, eight times at most, then refused as not the
     protocol. (Since 0.14.0 so is one whose last part starts with a dot:
     Versity's gateway lists such a name while it replaces an offer.)

## Alternatives

- **A setting naming the service** (`--s3-flavour garage`). Each difference
  would be handled where it is known, and every app built on efema would
  have to ask its users which service they run, and be right. A service
  that changes its answers in a release would need a new setting. The
  differences are told apart by what is in the answer, so nothing has to be
  asked.
- **Skip a key ending with `/` in a listing.** No retry, no pause. But the
  key is an offer half written: left out, a device that sent the batch from
  elsewhere does not see its own offer, and writes the batch a second time.
- **Take any `400` as a refused token.** It would also turn a request a
  service cannot read into a request for new credentials, and so hide it.
  Held to a request that carried a token, and to the one code RustFS uses,
  it changes nothing for a service that answers with S3's codes.
- **Test against Amazon S3 and Cloudflare R2 in CI.** Neither runs in a
  container; testing them needs an account and its money, and keys in CI.
  Left to the owner; the probe checks the condition on them before a write.

## Consequences

- MinIO, SeaweedFS, RustFS and Versity's gateway are checked to keep a
  stream on every push; Garage is checked to be refused. The table is on
  the guide [Without a server](https://lacodda.github.io/efema/guides/without-a-server/#services-checked).
- Temporary credentials are checked against two STS - MinIO's and RustFS's -
  including credentials waited out until they run out.
- A service not in the matrix is checked by the same tests, pointed at it
  through the environment; the head of `tests/bucket.rs` says how.
- The probe stays sequential: it cannot see a service that checks the
  condition when a request arrives and writes when its body has. The tests
  with writers at once can, and the guide says to run them first.
- The newest release of each service is what CI starts, so a release of a
  service that breaks a stream turns CI red on the next push, not on a
  device.
- Only the address with the bucket as its path is checked against a
  service; the form with the bucket as the host rests on Amazon's examples
  of the signature. (Since v0.15.0 every service serves its bucket at both,
  and the tests run at both.)
