> Historical note. The [world plan](../world/README.md) carries the goals forward. The [wire format](../../crates/larp-net/src/proto.rs) now includes a seat parent, not just a model.

# Shared ambient traffic and crowds

## Verified in p11.96 / build 92

- The public server enabled traffic. Two clients briefly mixed builds 91 and
  92 after restart, then both reported 92. Protocol 11 alone does not negotiate
  an ambient traffic feature level.
- Moving cars are usually represented by a driver's ped record with a car
  model, not by a persistent shared vehicle ID and a list of seats. The
  registry's standalone vehicle counts do not measure that traffic.
- Local traffic and replicas can coexist. Parked cars contributed to the same
  coverage threshold as verified NPC drivers. The result could suppress
  standalone traffic even though no moving replicas had appeared.
- Local retirement of distant NPCs ran before server handoff distance.
- NPC car creation lacked the equivalent occupied-site gate. A stale moving
  sample could decay to speed zero and incorrectly authorize hard recovery.
  Build 92 telemetry logged corrections up to roughly 200 m; the recording
  does not prove local passengers were aboard.
- Initial registry seeding does not carry the most recent complete entity
  state. The receiver waits for a datagram before materializing traffic.
- With no exact shared vehicle ID in player motion, same-model cars can make
  seat binding ambiguous. An NPC boarding an already tracked parked car also
  does not preserve a replicated driver/vehicle relationship.

## Implementation sequence

1. Fix the observed overlap, retirement, density, and false parking paths.
   Keep movement and parked-ped telemetry separate and aggregate it.
2. Add a separately negotiated traffic format. A server-issued vehicle
   instance has an owner generation, model, pose, damage and appearance.
   Drivers and passengers link to that instance and seat with one reciprocal
   binding. A car stays the same across parking, boarding and disembarking.
3. Have the server lease nearby population simulation to a stable owner, with
   explicit handoff and monotonic generation. Seed interested clients with
   complete, recent entity snapshots; use bounded motion deltas thereafter.
   Keep the old copy until a confirmed replacement is ready, with a deadline
   and authority fence. Do not assign ownership based solely on local model
   and distance or assume a silent player has gone.
4. Use a bounded exact-title vehicle enumerator. Distinguish unavailable
   enumeration from an actual empty road. Keep local population as a fallback
   outside shared coverage and preserve mission-owned entities.
5. Once the cohort supports the new format, enable it together for that mode.
   Do not make global client build equality a substitute for an explicit
   traffic capability or interest scope.

## Acceptance checks

Two clients in the same area see the same shared entity IDs, models, paint
and seats. Verify busy road traffic, two same-model cars at one junction,
a parked-to-driven transition, multiple passengers, owner leaving while an
observer stays beside the car, late join with delayed movement packets, and
brief loss/jitter. Assert one car per ID, no collisions caused by replication
overlap, no clear before verified local binding, and no hard recovery based
on stale data. Check both game modes independently and keep full vanilla
ambient simulation outside shared areas.

## Step 3, server side (staged, off by default)

`crates/larp-net/src/traffic.rs` wires the lease registry into the live
server behind `sixm-server --traffic-leases` (`Server::set_traffic_leases`).

- Capability: a game offers `traffic: 1` in its hello; the server answers
  `traffic: 1` in its welcome only when leasing is on. Older games and servers
  see nothing new. A zone is leased only when every game in it offered the
  format; one older game keeps the whole zone on population leaders, so two
  kinds of maker never share an area.
- Cells are 128 m squares (`ambient_registry::Cell`). Each fresh player wants
  its own cell and the eight around it; each wanted cell goes to the nearest
  fresh player (lowest id on a tie). A holder keeps a cell while it stays within
  two cells, so ownership does not flip at a boundary.
- A holder whose poses stop is not taken for gone: its lease runs out after
  6 s and only then moves. A player who leaves the server loses its cells on the
  next round. Every grant has a new, higher generation.
- `ServerMsg::TrafficCells` carries a holder's whole list (a missing cell is
  revoked), resent every 2 s with a 6 s deadline the game keeps on its own.
- In a leased zone, a Share of a ped or parked car is accepted only from the
  holder of the cell at its position (`share_unleased` counts the rest), and the
  population leader messages say no leader. A shared ped or parked car whose
  cell has another holder is handed to it (same object id, new owner epoch),
  so crossing a cell is a transfer, not a respawn.

Not in this step: the game mod does not offer the format yet
(`Client::connect_with_traffic`), so nothing changes in play until
`mods/sixm/src/npcs.rs` makes people and traffic from `Client::traffic_cells`
instead of the population leader. The exact vehicle instance and seat binding
(step 2) and complete baselines for late joiners are still open.
