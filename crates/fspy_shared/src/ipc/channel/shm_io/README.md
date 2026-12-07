# shm_io: a crash-tolerant frame channel over shared memory

One shared-memory region. Many writer processes append variable-length records; one receiver collects them once, when the channel's lifetime ends.

Three requirements shape the design:

1. **A writer may die at any instruction.** That must not corrupt the channel or cost another writer its records.
2. **A writer may outlive the channel.** The receiver never waits for one.
3. **The receiver must know whether it got everything.** Either it gets every record writers published, or sealing fails and it gets none.

## The region

Any zero-initialized shared memory works. In practice it is a sparse file mapped into every participating process, so only the pages someone writes cost real memory.

```text
| counters | descriptor table (one slot per frame) | payloads (the rest, grow up) |
```

Three `AtomicU64` words sit at the front, followed by one 8-byte descriptor slot per frame.

- The **claim counter** counts frames ever claimed in bits 0..=60. Bits 61..=63 are three independent close gates: the receiver sets bit 63 (`GATE_SEALED`) when it seals, a claim that overflows capacity sets bit 62 (`GATE_OVERFLOW`), and a writer that commits an abort payload sets bit 61 (`GATE_ABORTED`). Setting any gate stops further claims and lets sealing distinguish a second seal, a capacity overflow, and a writer abort.
- The **payload counter** counts payload bytes ever reserved (for both normal frames and abort payloads).
- The **abort slot** stores the descriptor of the first committed abort payload (or a dedicated sentinel for a 0-byte abort). A writer claims an abort payload with `claim_abort`, writes its opaque bytes, publishes the descriptor via CAS, and sets `GATE_ABORTED` with `Release`; `seal` reads `GATE_ABORTED` with `Acquire` and returns the committed bytes in `O(1)` time without scanning the descriptor table.

The mapping's size and the number of slots are the whole geometry, and every process attaching to a region passes the slot count it was created with. Payloads take what the table leaves. Attaching checks one bound: the counters and the table fit, and what remains is small enough for the descriptors' 32-bit offsets. Splitting 4 GiB at one slot per 64 bytes, say, gives ~67 million slots and ~3.5 GiB of payload room, which is tens of millions of records of a few hundred bytes; payload space runs out first.

Where the table ends and payloads begin never moves. Claiming needs no retry loop, because a writer checks each counter against a fixed limit using the value `fetch_add` returned. Overshooting a limit costs nothing: no counter says where data is, since every committed descriptor carries its own offset and length.

## Writing a frame

1. **Claim.** Check that no close gate is set, then two `fetch_add`s reserve payload bytes and a slot. No retry loop, no lock. A claim that does not fit fails after the fact, and sets `GATE_OVERFLOW` before the writer moves on.
2. **Fill.** The writer serializes into its payload span, which nobody else knows exists.
3. **Commit.** One store puts the payload's offset and length into the slot. Only the writer that claimed a slot ever writes it, so it needs no compare-and-swap. The receiver cannot see the frame before that store, and nobody touches the payload after it.

`FrameMut::finish` commits. What happens when it never runs is the heart of the design:

- **The process died,** mid-claim or mid-fill. The slot stays zero and the receiver ignores it. No cleanup code runs, because none exists.
- **The process abandoned the frame** and kept going. The slot stays zero and the receiver ignores that too, since it cannot tell the two apart.

So the channel asks one thing of its users: **publish a record before performing the action it describes.** A dead writer's missing record then describes an action that never happened, and a record refused after the seal describes one performed after the channel closed. The receiver drops both. A writer that records after acting, or that abandons a frame and acts anyway, breaks the rule and loses records with nothing said. The channel cannot see either one.

## When the region fills up

A 4 GiB region holds tens of millions of records, but not endless ones. When a claim asks for more room than the payload area or the table has left, it fails. The writer skips that record and carries on, because recording must never stop the program doing the work.

The loss is not silent. The failed claim sets `GATE_OVERFLOW` with `fetch_or` before it returns, and a receiver that finds that bit already set fails its seal with `SealError::Capacity` and hands back nothing.

Setting the bit first matters for the same reason publishing before acting does. If the receiver's read misses the bit, the writer set it after the seal, so the skipped record describes an action performed after the channel closed. And a writer that died before setting it never performed its action.

Because every gate bit closes the channel, the first lost record or writer abort refuses every later claim. Those records would only pile up in a result nobody can use.

A single frame holds at most `u32::MAX` bytes, since a descriptor cannot describe more. Such a claim is refused and reported the same way.

## Aborting with a payload

A writer that is about to perform an operation it cannot record calls `claim_abort(len)` to reserve an opaque payload span from the same payload bump allocator (zero-length aborts need no payload bytes and use a dedicated sentinel). Filling the span is exclusively owned; dropping `AbortFrameMut` before `finish()` leaves the channel open and complete, matching the publish-before-act rule.

`AbortFrameMut::finish` commits the descriptor into `abort_slot` with `compare_exchange(0, desc, Release, Acquire)` so the first writer wins, and then sets `GATE_ABORTED` with `fetch_or(..., Release)` (even on CAS failure, so a concurrent loser cannot return before `GATE_ABORTED` is visible). If a writer dies between winning `abort_slot` and setting `GATE_ABORTED`, sealing still succeeds unless another writer later aborts, in which case sealing reports `SealError::Aborted` with the first writer's committed payload. If the region cannot fit the abort payload, `claim_abort` sets `GATE_OVERFLOW` instead so the loss is never silent.

## Sealing and reading

Sealing ORs `GATE_SEALED` into the claim counter (`fetch_or(..., Acquire)`) and reads the old value. That one operation draws the boundary and shuts the gate without clobbering any other gate bit: claims at or before it are in, every later one fails. If any gate bit was already set, sealing fails with the matching `SealError`, checked in order when multiple gates are set: `AlreadySealed` if `GATE_SEALED` was set, `Aborted(AbortFrame)` if `GATE_ABORTED` was set (borrowing the committed abort payload straight from the mapping in `O(1)` time), or `Capacity` if `GATE_OVERFLOW` was set.

No slot is touched, so sealing a channel holding ten million frames costs what sealing an empty one costs.

`ShmReader` owns the mapping and lends out one `&[u8]` per committed span, straight from shared memory. It reads the table when asked, so a writer still filling a frame when the boundary was drawn may appear in a later read and not an earlier one. Dropping the reader releases the mapping.

## Why this is sound

- Finding frames never reads payload bytes, and every slot sits at a fixed place, so a half-written payload cannot be mistaken for metadata.
- The receiver reaches a payload only through its committed descriptor. The writer commits with `Release` and the receiver loads with `Acquire`, so a descriptor the receiver sees brings its payload bytes along.
- One writer owns each slot and writes it once. A slot goes from zero to committed and stops.
- Abort payloads follow the same single-assignment invariant (rule 4 in `layout.rs`): every aborting writer reserves a disjoint payload span, the first writer publishes `abort_slot` with `Release` and sets `GATE_ABORTED` with `Release`, and any concurrent loser synchronizes with the winner via the CAS failure `Acquire` before setting `GATE_ABORTED` with `Release`. `ShmReader::seal` loads the prior gate bits with `Acquire`, so whenever it sees `GATE_ABORTED`, `abort_slot` is guaranteed committed and the winning writer's payload bytes are visible and immutable.
- Close gates are set monotonically with `fetch_or`, so setting one gate never erases another or drops the claim count.
- No counter has to be exact. Both counters only climb, refused claims leave their increments behind, and the receiver clamps its snapshot to the table length, so a scribbled counter costs it a walk over empty slots.
- The receiver builds its borrows from a committed descriptor without re-checking it. That trusts the other processes to follow the protocol; one that scribbles random memory is outside the model. It is also why the receiver reads frames straight out of shared memory, with no copies and no checksums.

## Deployment note

Each page of the sparse backing file costs one fault the first time a process touches it, a few microseconds. That holds because `fspy_shm` turns off fault read-ahead: with it on, Linux filled the holes around every first-touched page with zeros, which cost half a millisecond per page.

## Files

| File        | Role                                                                                                          |
| ----------- | ------------------------------------------------------------------------------------------------------------- |
| `mod.rs`    | Public surface, and integration tests over a mocked region (`cargo miri test -p fspy_shared shm_io`).         |
| `writer.rs` | Claim a frame, fill it, finish it.                                                                            |
| `reader.rs` | Seal the channel, then iterate committed frames, with the argument for why its borrows hold.                  |
| `layout.rs` | What both sides share: the `repr(C)` shape, the descriptor format, the ordering contract, and `MappedLayout`. |

```mermaid
graph TD
    mod["mod.rs<br>public surface"] --> writer["writer.rs<br>claim, fill, finish"]
    mod --> reader["reader.rs<br>seal and iterate"]
    writer --> layout["layout.rs<br>what both sides share"]
    reader --> layout
```

Each file needs only the ones below it, so read from `layout.rs` upward.
