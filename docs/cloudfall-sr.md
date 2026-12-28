# Cloudfall SR replay and branch search

The transfer tool recognizes the Cloudfall Flight script together with the Observatory and NeedleLaunch objects. It retains the original allocation slots when compiling the map. The headless runtime handles stone damping, the force change in the tower and the forced stone refresh. Other map scripts still use the existing conversion path.

The full map is `HighTide_TowerFull.nmo` (tested SHA-256 `341e3640823a5efeee2799a431074529a856cd3fe2dc42800b7691f04370b16e`). The tower practice map is `HighTide_Tower.nmo`. Supply your own game files, map and recording.

## Build and convert

The example uses PowerShell, an x86-64 Windows host and the default Cargo target directory. In a separate copy of the game data put the intact map at `3D Entities/Level/Level_03.NMO`. Use a fresh output directory for each map to keep the stock assets unchanged.

```powershell
cargo build --locked --profile fast -p ballance-transfer --bin transfer
cargo build --locked --profile fast -p ballance-search --features physics-trace,x87-native --bin map_clock --bin map_beam
$bin = (Resolve-Path .\target\fast).Path
$movie = (Resolve-Path .\input.tas).Path
& "$bin\transfer.exe" .\game-copy 3 --pack .\cloudfall-replay\assets\runtime
Set-Location .\cloudfall-replay
```

For a JSON inventory of the original object table, geometry and groups, build the optional `map_dump` binary from `ballance-transfer` and run `map_dump LEVEL.nmo OUT.json`.

## Replay

These settings target Player 0.3.9, BML+ 0.3.14, TASSupport R3 with contact stabilization on, ordinary turns and slot 3. The clock takes a recording, an output CSV, a frame limit and a level number. Both tools look up `assets/runtime` under the working directory.

```powershell
$env:HS_SLOT = '3'
$env:BALLANCE_BML_VERSION = '0.3.14'
$env:BALLANCE_RELEASE_HELD_FORCES = '1'
$env:BALLANCE_NATIVE_FSIN = '1'
$env:BALLANCE_TASSUPPORT_R3 = '1'
$env:BALLANCE_LOSSLESS_TURN = '0'
& "$bin\map_clock.exe" $movie out.csv 999999 3
& "$bin\map_beam.exe" $movie 2000 1 --point-rows
& "$bin\map_beam.exe" $movie 2000 1
```

The two map tools select R3 held-key semantics with `BALLANCE_TASSUPPORT_R3=1`, including Enter on bit 8. On x86-64 with the `x87-native` feature, `BALLANCE_NATIVE_FSIN=1` selects the host's FSIN instruction. Its last bit can be CPU dependent. Leave it unset for the portable polynomial.

## Search protocol

The worker accepts a 264 Hz recording, a prefix length in raw frames and a worker count from 1 to 24. After `READY`, send one JSON object per line. Each branch pairs a parent index with a list of key masks. The second request here resumes the first stored result.

```jsonl
{"branch":[[0,[1,1,5,5]]],"raw":true,"store":true}
{"select":[0],"branch":[[0,[5,5,1,1]]],"raw":true,"pickups":true}
```

- Each mask lasts two frames by default or one with `raw`. Use `samples` for increasing one-based counts of frames played in a branch. The final frame is included automatically.
- `store` saves terminal states for the next `select`. `advance` replaces the frontier with all terminal states. `reset` returns to the initial prefix. An empty result for a rejected candidate has no checkpoint.
- Results are in request order. Each sample contains position (3), linear velocity (3), angular velocity (3), sector, energy, lives, orientation (4), ball type and SR time in milliseconds. While a body is absent during respawn, its type and motion fields are zero.
- `pickups` appends a 32-bit mask in map placement order. Bit zero corresponds to the first entry printed by `--point-rows`. The full map has 19 point placements and tower practice has 5. `--events` prints each observed bit change.
- With `contact_ids` the last sample also has six values per watched body. These are the contact count, peak normal impulse, signed Z normal at that peak, first and peak frame indices, and summed normal impulse.

## Optional caches

Append `,search-joint-cache,search-proximity-cache` to the search build's feature list to opt into both caches. Each feature can be enabled independently. Neither is on by default. The joint cache checks exact input bits per thread. Set `BALLANCE_CHECK_JOINT_CACHE=1` to recompute hits and assert matching outputs while debugging. The proximity cache reuses unchanged hull ranges and avoids copying empty refresh maps.

## Verification and limits

The tower is sector 4 on the full map and sector 2 in practice. On entry the force table changes to 1.84. Transformation applies the new force. Exit restores 0.92. The stock pad transform handles the long transfer. The native handler follows sector changes directly. The original graph polls at intervals, so verify contacts close to those transitions in Player. FOV and decorative effects are outside the headless simulation.

Compare the same recording and map in both runs. Check scene XYZ, linear and core angular velocities, energy, lives and SR time using float32 values where the logger provides them. The SR field can be empty during startup. Stop at `OnGameOver` if the logger keeps recording a fallen ball. At successful settlement the clock can have one additional `OnPreEndLevel` row. Compare that row with the TASSupport settlement log.

Replay shortlisted routes from the start. In a mixed HS13 search, a branch restored after other candidates missed the last 220-point pickup despite matching sampled motion. The same behavior was observed before these caches were added. A full replay is the reference for scoring.
