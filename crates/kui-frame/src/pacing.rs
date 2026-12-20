//! The vsync'd pacer.
//!
//! The owner ruled on 2026-11-19 that KUI never tears: every present is
//! synchronised to the display's refresh, on every display. Latency is
//! cut inside that by placing each present call late in its refresh. A
//! [`Pacer`] answers, for each frame of a window, when to start it, which
//! refresh it targets, and when to make the present call. It is pure: the
//! host gives it the time (stamps on the [`crate::timings::stamp_ns`]
//! clock) and the presented readings, and it reads no clock, takes no lock
//! and allocates nothing after [`Pacer::new`]. It productises the V3' pacer that session 7
//! measured in a probe branch, without that probe's timer.
//!
//! # The rules
//! 1. **One pending.** Frame k+1 starts once frame k's present call is made
//!    and frame k's call instant has passed; it aims at `target_k + T` or
//!    later, so no refresh is planned twice. Nothing waits on a reading. A
//!    wake later than half the frame's work, or [`PACE_MAX_SPIN`] if that is
//!    more, plans the frame again for the next refresh it can make; a frame
//!    planned again and woken late again is planned from the wake and
//!    starts at once, so a stalled host loses no frame and skips nothing.
//!    One exception: a plan a path change moved back is taken as it was
//!    before the move, if that is on time and no later than the clock's
//!    plan ([`Pacer::leave_path`]; counted in `restores`, not as planned
//!    again). A plan so taken back and woken late again is planned as a
//!    first late wake.
//! 2. **The presented grid** ([`PresentedGrid`]). T and the refreshes are
//!    learned from presented times, never from link timestamps: a presented
//!    time is when the frame reached the glass, the compositor's depth
//!    included, and a link timestamp is the refresh the link reports, not
//!    when a frame of ours reached the glass. Under vsync even the 165 Hz
//!    DELL's link gaps sit on its period (session 7), but a gap's length
//!    says nothing of its phase against the glass. A display move or a rate
//!    change ([`Pacer::follow`]) resets all of it.
//! 3. **Every unread frame** is tracked in a ring of [`UNREAD_SLOTS`]: each
//!    reading, the older ones too, reaches the grid, the floor and the skip
//!    judge, and the reserve unless it was queued behind a late frame. A
//!    frame planned on a path the window has since left reaches the grid
//!    only (rule 4).
//! 4. **The floor and the skip.** The floor is the lowest glass − target,
//!    in whole refreshes, over the last [`FLOOR_SPAN`] of readings. A reading
//!    at floor + n skips n targets (at most the drawables: a queue is no
//!    deeper, and more lateness is a stall), and nothing is judged again
//!    until a frame planned after that skip reports (the drain rule): the
//!    frames planned before it are queued behind the late one. The floor-rise
//!    rule: [`FLOOR_RISE_READINGS`] judged readings in a row at the same
//!    higher level, each the display's (not a reserve, cost or GPU miss),
//!    make that level the floor. A drain can fail once (in session 7's
//!    `V3P3L2-dell-r1`, frame 1529 still landed two late after a skip, and
//!    the second skip drained it), so one failed drain does not raise the
//!    floor: raised there, the queued frame would have stayed, one refresh
//!    late, until a probe drained it. With no skip while the floor rises,
//!    no hold's queue would ever drain: at one frame a refresh, a queue
//!    only drains by a skip.
//!
//!    The rise's check (F-303). A frame called with less lead than the
//!    path needs lands a refresh late too, and its call is as early as the
//!    clean frames' at the same lead, so the reserve reads it as the
//!    compositor's: on the DELL, where the latch edge wanders, three such
//!    readings raised the floor while m was too low, every frame then read
//!    on time against it, m descended to its minimum, and the run stayed a
//!    refresh deep (two of nine reference runs in the 2026-11-23 windows).
//!    So the third reading, when its frame was called below the reserve's
//!    ceiling, raises nothing yet: it skips as the drain rule says, and the
//!    next frame is called at the ceiling, as the first floor is read. That
//!    frame is the pacer's measurement: the reserve does not read it, and
//!    the pacer judges its landing itself. Landing as deep, it raises the
//!    floor. Landing at the floor, it suspects the lead the readings were
//!    called with, and the floor stays; but a display stall that ended
//!    between the third reading and the check reads the same, so nothing
//!    steps yet. One of the next three judged frames called below the
//!    ceiling landing a refresh late again, read as the display's,
//!    confirms it: the reserve takes a proven miss
//!    ([`ReserveController::proven_miss`]: m, or E, steps up, remembered,
//!    and the lead window's leads go), and that reading starts no rise.
//!    Three on time clear it, as does one of ours late, a stretch, a frame
//!    after idle or read off after an idle gap (the stream paused), a floor
//!    change or a new plan, path or display. A stall that ended does not
//!    come back on cue; a lead too low misses again at once.
//!    A path that really went a refresh deeper costs three skips (the third
//!    reading's with the check), not a skip on every judged reading for a
//!    second. A frame after idle drops a check not yet planned, as does a
//!    frame planned again after idle by a late wake; a check whose frame
//!    has no reading, is queued, given up or abandoned is dropped, and so
//!    is one whose frame was ours to miss (its call or its GPU end came
//!    late, so it says nothing of the path) or came after idle, and one
//!    still pending when the floor moves; the rise is read again (a frame
//!    planned at the ceiling for a check dropped before it started is led
//!    again, on its target). A check frame is judged against the floor its
//!    rise was read on, and kept only when it lands there. A new
//!    plan, path or display drops it, and the rise's count, with the
//!    frames in flight ([`Pacer::set_plan`], [`Pacer::set_path`],
//!    [`Pacer::follow`]). A measurement arm's fixed lead is not checked:
//!    no step would move it.
//!
//!    While the floor stands above the lowest the window's path has read,
//!    the reserve does not step down until a probe has run at that floor
//!    ([`ReserveController::hold_descent`]): the frames read against a
//!    floor no probe has tested would teach it a lead the path may not
//!    take. A probe due on a frame after idle counts as run: no queue
//!    stands in front of that frame, so the floor it reads is the path's,
//!    and a stream of such frames (a chart throttled to 30 Hz) would
//!    otherwise hold the descent for as long as it lasts. A probe counts
//!    as run when its frame starts, not when it is planned (F-509): a
//!    floor change read during a probe plan's wait does not take that
//!    probe back, since its frame is read at the new floor, as a present
//!    deadline's frame always was. And when the floor moves, the reserve
//!    forgets its phase and the leads it read at the old depth
//!    ([`ReserveController::floor_moved`]).
//!
//!    The probe. Presented times cannot tell a deeper path from a queue: a
//!    frame queued behind a late one lands as late as a deeper path would
//!    put it. So the first judged reading on a new grid skips one target,
//!    and so does the first after each such probe, until two in a row
//!    change nothing (a startup queue drains a target at a time, and a hold
//!    landing on a probe hides its drain: session 7's `V3P3L4.5-dell-r2`
//!    landed its first 20 frames two refreshes late and every later one one
//!    late, once a skip drained it). A hold on each of the two would hide a
//!    queue they leave behind, and nothing probes the floor they leave
//!    again. In the 2026-11-20 window, `P3R-dell-r2`'s startup probes, at
//!    the start of a burst after a rest, when the DELL holds often, each
//!    read a repeat and no lower lateness, and the run spent 10 s a refresh
//!    deeper than the DELL's steady path: a deeper path or a hidden queue,
//!    which nothing tested again. So one more probe confirms that floor, on
//!    the first steady reading at it once frames have run
//!    [`PROBE_FIRST_GAP`] without a pause (from the startup's end, or from
//!    the latest frame after idle): one repeat a grid where the floor is
//!    the path. While the floor then stands above the lowest one the path
//!    has read, a judged reading at the floor skips one target
//!    [`PROBE_FIRST_GAP`] after the floor got there (each floor change
//!    starts this ladder again; a probe already due then, its frame waiting
//!    for its start, runs at the new floor and counts as its first), then
//!    twice that later. A path that came
//!    back shows at once (the floor is the lowest reading). When
//!    [`LADDER_PROBES`] probes in a row change nothing, the floor is the
//!    path's lowest from then on (F-758): a lowest read too low (the DELL's
//!    first frames on arrival land a refresh shallower, so its startup
//!    probes read 1 on a path two deep, and the 2026-12-08 window run
//!    probed it on a doubling ladder to a minute, each probe a repeat and a
//!    chance at a shallow landing) is raised, and a path still deep costs
//!    two repeats in its first second. If the startup's confirming probe is
//!    still due (it waits while the floor stands above the lowest), it runs
//!    on the next steady reading. Two probes can be wrong: a compositor
//!    miss on each probe's frame hides both drains (the DELL's misses
//!    cluster, and clustered misses are what raise it to a false 3), and a
//!    path can come back shallower later; either leaves every frame a
//!    refresh deep, and a miss's skip drains only the miss's own refresh.
//!    So a lowest floor the ladder set is rechecked (and once, a lowest
//!    brought back over a lowering: F-805, below; in full screen, any
//!    lowest above 0, F-1078, below), until two rechecks
//!    read it unchanged with no re-arm between: one probe
//!    [`RECHECK_FIRST_GAP`] after the first steady reading at it once the
//!    confirmation has run, its drain guarded as below. The wait runs on
//!    while the floor stands above the lowest (the DELL's false rises come
//!    about every 15 s and would put off every longer wait), and a recheck
//!    due then runs on the first steady reading back at the lowest. A frame
//!    after idle starts the wait again: nothing is queued in front of it,
//!    so it reads the path as a recheck would. The first frame judged after
//!    the recheck's skip gives its verdict. Read at the lowest, the path is
//!    unchanged: the first time, the recheck runs once more; the second
//!    time with no re-arm between, the rechecks stop until something
//!    re-arms them: each repeats a refresh, and one a minute for as long as
//!    frames run is a cost with no gain (the owner's ruling, 2026-12-09,
//!    which ended them at the first; lane P's amendment after the council's
//!    R1 read, kept at the 2026-12-10 ruling, at the second, for the blind
//!    verdict below). Read late, or after idle, or below the lowest and
//!    then dropped by the guard (a miss inside its run and a lone early
//!    landing read alike), it is inconclusive, and due again after the
//!    next steady reading at the lowest. Each recheck after a lowest's
//!    first, after an unchanged one or an inconclusive one, waits twice
//!    the wait before it, from [`RECHECK_FIRST_GAP`] up to
//!    [`RECHECK_MAX_GAP`], so a display whose first frame after an empty
//!    target lands early most of the time is rechecked once a minute, not
//!    every 4 s, for as long as frames run (a chosen cap); a re-arm starts
//!    the wait from [`RECHECK_FIRST_GAP`] again. Read late is a
//!    miss on a path unchanged, or a hold of two refreshes or more on one
//!    that came back: a miss or hold of one refresh on the recheck's
//!    frame, with the path back a refresh shallower, lands it at the
//!    lowest, and the frames behind it queue at that depth, so the recheck
//!    reads the path unchanged, blind (on the DELL, whose misses meet about
//!    6 % of frames, about that share of the rechecks at a false lowest).
//!    The second recheck, at the doubled wait, reads the path again: the
//!    rechecks end blind only when both meet such a miss (on the DELL,
//!    about 6 % of 6 % if misses 8 s apart come independently), for one
//!    more repeat a lowest the ladder sets. An
//!    inconclusive recheck between the two is no verdict: it keeps the
//!    first.
//!    Read lower (the guard lowers the floor), or lowered by any later
//!    reading, a lowest that held a recheck has the new lowest rechecked in
//!    its turn: a recheck drains one target, and the level under it can be
//!    one more; so is a lowest the ladder sets again. A startup lowest
//!    holds none, and on the desktop neither does a lowest a reading lowers
//!    from it (in full screen both do, below). A display, mode or rate
//!    change ([`Pacer::follow`]) starts the grid and every lowest again, as
//!    a new pacer does. On the desktop a path change re-arms nothing: a
//!    path keeps where its lowest's recheck stood, done or not (below), bar
//!    a lowest it keeps over a lowering not yet confirmed (F-829, below).
//!    Once the recheck is
//!    done, a path that comes back shallower, or came back behind such
//!    misses, is read only by frames after idle (nothing queued in front of
//!    them; their readings are not guarded and lower the lowest, which
//!    re-arms the recheck, and a refuted lowering arms one): in a stream,
//!    the first; lone frames (below), a lone run's last; or it is found
//!    again by the startup probes after a display, mode or rate change. A
//!    skip's drain
//!    does not read it: once the reserve has stepped the lead under the
//!    path's need (below), the drain's frames land at the old depth, and a
//!    miss's skip drains only its own refresh. Until then every frame lands
//!    a refresh deep.
//!
//!    In full screen (F-1078) a lowest above 0 that no led frame has tested
//!    is rechecked too, and soon: the startup's, one a reading lowered, and
//!    one the path takes back on its return, whatever its recheck stood at.
//!    The first waits [`FULL_SCREEN_RECHECK_FIRST_GAP`], the next ones
//!    twice the wait before, up to [`RECHECK_MAX_GAP`]; two read unchanged
//!    end them, as any. A full-screen path on the panel is decided per
//!    entry, direct about half the time: a direct one whose first frames
//!    land a refresh deep (a GPU-time spike as they start, or E under the
//!    latch edge) queues every frame there, E descends under the slack, and
//!    in the 2026-12-11 runs the frames stayed a refresh deep for 17 s, at
//!    about twice the call-to-glass time, until a disturbance moved the
//!    floor. A lowest the ladder sets, or one brought back over a lowering,
//!    waits [`RECHECK_FIRST_GAP`] as on the desktop: on a display that lands
//!    a refresh shallow after an empty target, each recheck is a chance of a
//!    false lowering. On every path, a recheck due while G-hat with
//!    [`crate::PACED_RESERVE_MIN`] comes over the reserve's ceiling waits
//!    until it does not: its led frames would land where their GPU ends
//!    (at a lowest of 1 exactly; at a deeper one the wait is the safe
//!    side, as a path that lands frames when they are ready reads as a
//!    direct one, and a direct path under such a load waits it out a
//!    refresh deeper than it needs), and two such verdicts would end the
//!    rechecks blind. While it waits, every steady reading at the lowest
//!    asks again, out of line: for the session under a GPU load that never
//!    lifts. Under it, with G-hat from about 3.5 ms to 5.75 ms on the
//!    panel, a recheck runs but its frames cannot hold depth 0 (E under the
//!    ceiling less G-hat is under the path's need), and may read it
//!    unchanged. A recheck whose frame's GPU end comes later than
//!    [`crate::PACED_RESERVE_MIN`] before its target (its submit and its
//!    G-time), or whose G-time is not known when it is read (at its lowest
//!    the G-time is known unless the GPU ended after the next submit;
//!    below it, the guard holds the reading, so no verdict reads a frame
//!    at depth 0), or which its plan could not lead by G-hat and that much
//!    (its call and G-hat), is inconclusive however it lands. A build that
//!    always leaves its frame less room than that reads every recheck so:
//!    it never ends them, and costs one skipped target each
//!    [`RECHECK_MAX_GAP`]. A lowest of 0 holds no recheck, on any path:
//!    nothing lands shallower than a Fifo present on its target, and a
//!    queue at 0 shows as a floor above the lowest, which the ladder reads.
//!    At a full-screen lowest of 1 a recheck leads its frames no deeper
//!    than a direct path needs, G-hat and a third of the refresh measured:
//!    deeper, a composited path one refresh deep lands them at 0 too, and
//!    the lowering undoes itself at the frames' own lead. A full-screen
//!    lowering to 0 is kept alive while it waits for its confirmation: E
//!    climbs to the path's need, a step for each two misses, and a
//!    lowering made with E low climbs for longer than the floor window
//!    keeps its depth-0 reading. Once that reading is half a
//!    [`FLOOR_SPAN`] old, the frame planned for a skip is led as a
//!    recheck's is, at that lead; at 0 its reading renews the window, and
//!    deeper it renews and refutes nothing, and the next skip's frame
//!    tries again; a deeper one drains what lies past the floor, as any
//!    late frame. Only while E climbs: a keep-alive is led only once E
//!    stands a step above where it stood at the lowering or the last
//!    keep-alive, while the frame's own lead is under the keep-alive's,
//!    only with room for that lead, and never under a fixed lead; with E
//!    standing still the window ages out as before. So a lowering takes at
//!    most (T/3 - E at the lowering) / step keep-alives, each renewing the
//!    window for up to [`FLOOR_SPAN`] (about 38 on the 120 Hz panel from E
//!    at -1.0 ms; on the call plan with no fixed lead, m in E's place and
//!    G-hat + T/3 in T/3's, with G-hat as it stands), and its hold ends
//!    when E reaches the path's need or stops stepping. On a present
//!    deadline a solve, its wake or one made while it waits, up to its
//!    tolerance late for a keep-alive's start, is still one while its own
//!    start is ahead, led at its room: as shallow as the lead less the
//!    tolerance, and always above its own lead. No count cap: one was
//!    tried and dropped (F-1078 round 2), since E climbs only at floor 0,
//!    and a cap split the climb and repeated more refreshes in all.
//!
//!    A recheck's frames are led deep (F-780, option (d)). At a lowest
//!    read too deep (a false rise the ladder kept), every frame lands with
//!    a refresh of slack, so the reserve reads every lead clean and steps
//!    it down, under what the path needs once it comes back: a recheck
//!    called at that lead lands at the old depth, and reads the path
//!    unchanged however often it runs. So the frame a recheck's skip is
//!    applied to, and the two after it that confirm its landing to the
//!    guard below ([`FLOOR_DROP_READINGS`]), are called with the most lead
//!    their decide can still make on their own targets, up to the
//!    reserve's ceiling (never on a later target, which would cost a
//!    refresh), and held; the descent itself is not held. The reserve
//!    reads none of them, nor does the rise check's suspect: their lead is
//!    the pacer's measurement, as a rise check's frame's is. The pacer
//!    judges their landing as it judges a rise check's frame (a cost or
//!    GPU miss on one is ours, and joins no floor-rise run). This rests on
//!    the assumption the rise check (F-303) rests on: a frame called at
//!    the ceiling lands no shallower than a frame called with enough lead
//!    for the path, so its landing reads the path's depth, not one only
//!    the ceiling's lead reaches. A recheck
//!    read, or dropped (a frame after idle, a path, plan, floor or display
//!    change), leaves its frames still to plan led as any, and a plan held
//!    deep is led again; one its frame's acquire spends (rule 7: the frame
//!    started before the recheck came due) is not led deep, and is
//!    inconclusive. The cost, once a recheck: its three frames are called
//!    up to the ceiling less their lead earlier.
//!
//!    The shallow landing (F-691 (b)). The DELL shows the first frame
//!    planned after an empty target, with nothing queued in front, a
//!    refresh early about a quarter of the time, and the next one too about
//!    half the time after that; read as the path, such a landing drops the
//!    floor below the path, every frame after it reads late, and each skip
//!    and probe that follows is another chance (in the 2026-12-08 window
//!    run, about 76 of a hold's 184 repeats). So a reading below the path's
//!    lowest floor on the first frame judged after a skip or probe waits,
//!    read by neither the floor nor the reserve, and so does each reading
//!    below it after that one; the [`FLOOR_DROP_READINGS`]th in a row
//!    lowers the floor to the highest of them, and a reading at the lowest
//!    or above, or a frame after idle, ends the run unread. A path that
//!    came back costs two readings' wait; a lone early landing after a skip
//!    or probe, nothing. A frame planned again for an unwarmed lead (F-841)
//!    leaves the target before it empty too, and repeats come far more
//!    often than skips (one a run of unwarmed frames); so may the frame
//!    right after it, whatever left its target empty (the repeat's longer
//!    lead or late call, in the window run's misses). Their own readings
//!    below the lowest open a run [`REPEAT_GUARD_READINGS`] long, whatever a
//!    skip's mark does (the frame's lead carries it), and a path that came
//!    back read in one costs eleven readings' wait. A stream slower than the
//!    display whose frames are unwarmed is read as a warm one, bar its
//!    repeats and their next frames. A repeat drains the queue
//!    behind an older frame's late reading still to come, as a move does
//!    (rule 7): that reading's skip leaves no second target empty. A frame
//!    after idle, or after a target the stream itself left empty otherwise,
//!    is not guarded: its landing is read as it comes.
//!
//!    The lowest floor is the window's path's (F-708). Full screen is
//!    another surface, often a refresh shallower than the desktop: with one
//!    lowest floor a grid, a window back on the desktop stood above full
//!    screen's floor and was probed about once a minute for as long as it
//!    stayed (on the panel, a repeat 44, 46 and 50 s after leaving full
//!    screen, then about every minute). A path change
//!    ([`Pacer::set_path`]) starts the floor again: the frames in flight
//!    were planned on the path left, and their readings move neither the
//!    floor nor the lowest floor (nor the reserve); the first reading of a
//!    frame planned on the new path starts its floor. A probe due on the
//!    path left is dropped: it tested that path. The lowest floor the
//!    window read on the new path when it was last there comes back with
//!    it, once that path's startup probes and their confirmation had run
//!    and no skip was draining, or, with no confirmation out, once the
//!    ladder had set it (a skip draining or not: a recheck not done reads
//!    it again), with where its recheck stood: one done stays done, one
//!    not done (due, or its verdict still to come on the path left) is due
//!    again its wait (doubled as it stood) after the first steady reading
//!    back there;
//!    left sooner, the path keeps no other lowest than the one the window
//!    stood on. A path not yet read on the grid starts with startup probes,
//!    as a new grid does.
//!
//!    After idle. A frame planned more than (drawables + floor) refreshes
//!    after the previous target has no queue in front of it: every frame
//!    before it reached the glass long ago. Counted in whole refreshes,
//!    with an eighth of a refresh's tolerance: a target the grid puts just
//!    past the edge's refresh, by a presented time's jitter or by the phase
//!    the grid drifted through during a rest, is still on it; the adaptive
//!    panel's half-refresh steps stay past it. A skip or probe still due
//!    then is dropped, not applied to it (it would only show the frame a
//!    refresh later; a probe dropped so tested nothing and does not double
//!    the gap to the next), and its reading does not count toward the
//!    floor-rise rule (a frame after idle can land deeper than a steady one
//!    for reasons no queue explains). A rest keeps the floor read before
//!    it, as if read with the first reading after it: a gap of more than
//!    [`FLOOR_SPAN`] between readings, or, once the path has a lowest floor,
//!    a lone frame (after idle, and presented more than [`IDLE_GAP_PERIODS`]
//!    refreshes after the newest, counted as rule 5 counts a pause), whatever
//!    its gap (F-775: the span is a strict compare, and a once-a-second frame
//!    sits on it, 165 of the DELL's refreshes 0.5 ms short of it, 75 of the
//!    LG's over it). Alone in the span, that reading would be the floor, and a
//!    burst whose first frame landed a refresh deeper would run a refresh
//!    late until the first probe, [`PROBE_FIRST_GAP`] later. Judged against
//!    the kept floor, it skips, and the burst drains. The floor is kept
//!    across every such rest, so while frames come alone it is the lowest
//!    reading since the last burst; a burst's own readings replace it within
//!    [`FLOOR_SPAN`], and a path that went deeper becomes the floor by the
//!    floor-rise rule (four skipped targets, with the check's). So a lone
//!    frame that lands deeper than the kept floor (the DELL's first frame
//!    after a rest often does) is stamped, and a present deadline aimed, by
//!    the kept floor: it reaches the glass a refresh after its stamp, never
//!    before (one that lands shallower than the kept floor is rule 8's third
//!    exception). Lone frame by frame is also a stream more than
//!    [`IDLE_GAP_PERIODS`] refreshes apart: at most 20 frames a second on the
//!    DELL, 14 on the 120 Hz panel, 9 on the 75 Hz LG (a spinner, a GIF, a 10
//!    Hz ticker). It keeps the burst's floor while the run below allows, and
//!    those of its frames that land deeper reach the glass a refresh after
//!    their stamps: content a refresh old and deadline frames a refresh late,
//!    on frames no input drives.
//!
//!    A lone frame below the path's lowest lowers the floor only as the last
//!    of a lone run (F-781): at least [`LONE_DROP_READINGS`] lone readings in
//!    a row below the lowest, the newest at least [`LONE_DROP_SPAN`] after
//!    the first on the presented clock. It lowers the floor to the highest
//!    level the run read; before, the lowest goes to the window in its
//!    place. Alone, a frame says little of the path's depth: the DELL lands a
//!    frame after an empty target a refresh shallower about a quarter of the
//!    time, and the next one too about half the time after that. The
//!    readings a run needs, by how often lone frames come:
//!
//!    | Lone frames come | Readings | A real lowering after |
//!    |---|---|---|
//!    | Slower than about 1.14 Hz (bursts only, slow clocks) | 5 | 5 lone frames |
//!    | At 1 Hz (a clock) | 5 | 4 s |
//!    | At 2 Hz (a caret) | 8 | 3.5 s |
//!    | At 4 Hz | 15 | 3.5 s |
//!    | At 10 Hz (a ticker) | 36 | 3.5 s |
//!    | At 20 Hz (the most the DELL counts as lone) | 71 | 3.5 s |
//!
//!    A lone frame lowers the floor falsely as often at any cadence: about one
//!    in 1,364 when the shallow landings are independent (1,354 in the Sim,
//!    `the_lone_counts_false_rate_in_the_sim`; on a 1 Hz clock about every 23
//!    minutes), about one in 94 when they run as the DELL's model has them (88
//!    in the Sim; about every minute and a half). Faster than about 1.14 Hz
//!    the span makes it far rarer: in runs, a 10 Hz ticker needs 36 shallow
//!    landings in a row, and the Sim found none in 3,000 of its lone frames
//!    (`a_ten_hertz_lone_stream_in_runs_lowers_the_floor_nowhere`). How often
//!    they run across rests on the real DELL is not measured; it decides the
//!    count, and is to be read (F-807). This rule is a stopgap until that
//!    reading.
//!
//!    Once lowered falsely, the floor is not the path's, and frames stamped on
//!    it reach the glass a refresh after their stamps until it comes back. A
//!    lowest read lower stays provisional (F-805, below): the next lone frame
//!    that lands at the path's depth brings the lowest and the floor back (in
//!    the Sim's 1 Hz lone-only app, the next lone frame in 8 of 8 runs; with
//!    the DELL's shallow landings, in 14 of 16, the others at the second or
//!    third). The reserve keeps judging against its leads from before the
//!    drop, so a burst's late frames read as the display's: the floor-rise
//!    rule raises the floor, and the lowest before comes back with it. What
//!    the next burst pays (the F-805 council's Sim, 20 runs a row, against
//!    the same burst with no false floor): with no shallow landings in it,
//!    nothing (2.0 repeated refreshes in its first second, the same; the
//!    floor back within 18 ms; E unmoved); with them, 2.9 to 3.4 against 2.3
//!    to 2.6, the floor back within 18 ms in most runs (0.4 s at the worst),
//!    and E unmoved in most runs, up to 0.3 ms (a kept rise check can still
//!    prove a miss the shallow landings made, F-817). A false floor opened
//!    mid-stream behind a probe's skip costs about 6 repeats in the first
//!    second without them (2 with no false floor), the floor back within
//!    0.12 s, and 8.3 to 9.2 with them (2.5), the floor back within 0.16 s
//!    in most runs (1.4 s at the worst). Bursts of 200 to 300 ms
//!    after a false floor have it back in the first burst without them;
//!    with them, a burst repeats 0.3 to 0.5 refreshes at a lead within
//!    0.08 ms of the same bursts' with no false floor. Before F-805 the
//!    floor's move cleared the reserve's lead window, so every late reading
//!    called under the ceiling was the reserve's own
//!    ([`Landing::ReserveMiss`]) and joined no floor-rise run: the floor came
//!    back only once [`FLOOR_SPAN`] aged the kept reading out, and bursts
//!    shorter than that kept it. The next burst repeated 41 refreshes in its
//!    first second without the shallow landings and 12 to 14 with them, and
//!    those short bursts 7 to 10 a burst at a 4.4 ms lead, never back.
//!    Each burst's first frame counts in the run too, so the burst that lowers
//!    can be one an input opened. Lowered on each shallow landing, as before
//!    F-781, the floor went false every few seconds. A path that did come back
//!    shallower is read so: its lone frames below the lowest, stamped at the
//!    lowest, reach the glass a refresh before their stamps up to the run's
//!    last (rule 8), and each reading the run needs over the guard's
//!    [`FLOOR_DROP_READINGS`] costs one more burst a refresh deep. A burst's
//!    steady frames may not read it (under a lead the reserve stepped under
//!    the shallower path's need they land at the old depth whatever the path,
//!    so a steady reading at the lowest starts no run again), nor a done
//!    recheck. The run starts again, count and span, on a lone reading at the
//!    lowest or deeper, a lowered lowest, a path change and a display, mode or
//!    rate change.
//!
//!    A lone frame held at the lowest opens the guard's run (F-806): the
//!    burst's next frames below the lowest wait with it, and the
//!    [`LONE_GUARD_READINGS`]th reading in a row, the lone frame's the first,
//!    lowers the floor to the highest of them. A reading at the lowest or
//!    above, or another frame after idle, ends the run unread; one that held
//!    no reading yet ends quietly (no dropped run is counted, and a recheck
//!    is not read). Before, a burst's second frame that landed below the
//!    lowest after its lone first frame did was neither lone nor guarded (the
//!    guard opened a run only on the first frame judged after a skip or
//!    probe), so it lowered the floor at once, whatever the lone count: about
//!    every 10 to 17 bursts in the Sim. A lone run's last reading opens no
//!    run: it lowers the floor itself.
//!
//!    A lowest read lower is not the path's until steady readings confirm
//!    it (F-805), whichever way it came down: a lone run, a guard run, or a
//!    steady reading below it. The lowest before it is kept beside it, with
//!    where its recheck stood. A rise of the floor (the rise's check landing
//!    as deep, or a rise read with no check possible) refutes it, and so
//!    does a lone reading at that lowest or deeper: the lowest before comes
//!    back with its recheck (one running then is armed again: the frames it
//!    read are gone; one done, or none, is armed for one recheck), the
//!    ladder starts again, and on a lone reading the floor comes back to it
//!    too, as a lone frame there rests. Before, the false lowest stayed
//!    until the ladder rebased it, and while it stood the guard did not
//!    hold a landing at it (not below the lowest): each shallow landing
//!    dropped the floor again at once. A refutation can be wrong: the
//!    display's misses can raise the floor over a real lowering, and the
//!    path's frames then queue a refresh deep at the floor brought back,
//!    where only a recheck drains them (with none to come, they stay: 1315
//!    of 1317 readings over 8 s in the Sim). The one recheck runs once
//!    steady frames have stood at the lowest for its wait with no pause (a
//!    frame after idle starts the wait again): [`RECHECK_FIRST_GAP`] armed
//!    afresh, longer for one that stood armed after rechecks (up to
//!    [`RECHECK_MAX_GAP`]); it finds the path unless its verdict is blind,
//!    as any recheck's can be. After a false lowering it reads the path
//!    unchanged, one skip's cost, and is done; where the frame after a skip
//!    lands shallow it can read inconclusive (armed again at a doubled
//!    wait) or lower the lowest again, for a rise to refute (in the Sim's
//!    long DELL replays, 4 more of 1024 touch a floor of 1). A path change
//!    before the confirmation keeps the lowest before for its path, its
//!    recheck brought back as a rise's restore brings it (F-829): a real
//!    lowering the change cut off comes back with that lowest, and the
//!    path's frames queued a refresh deep at it, as after a restore, and
//!    the one recheck finds the path; a false one costs that recheck. Left
//!    with a skip still draining (F-708 mid-drain), the path keeps no
//!    lowest and starts with startup probes on its return.
//!    [`LOWEST_CONFIRM_READINGS`] steady readings in a row at the new lowest
//!    confirm it: each judged, clean, at the floor with the floor at the new
//!    lowest, and not the first judged after a skip or probe. That frame is
//!    the one the DELL lands a refresh shallow, so a rise check kept at the
//!    new floor (its frame comes after the rise's skip) confirms nothing. A
//!    frame after idle, or a reading the guard holds, neither counts nor
//!    ends the count, so it carries across bursts; any other reading starts
//!    it again. A second lowering before the confirmation keeps the first's
//!    lowest and starts the count again; a path change keeps the lowest
//!    before for its path, not the new one; a display, mode or rate change
//!    drops both. A false lowest whose floor ages out under [`FLOOR_SPAN`]
//!    leaves the floor above it: the ladder probes that floor, and its
//!    re-base settles the lowest. A stream of frames after idle neither
//!    confirms a lowering nor refutes one (its frames are not steady, no
//!    rise reads them, and none is lone), and a real lowering read by lone
//!    frames alone stays unconfirmed until steady frames read it. The
//!    reserve's reference kept at a lowered floor has three gaps: a
//!    lowering right after a rise, before a clean frame joins the reserve's
//!    window again, keeps none (the rise's move cleared the leads), so the
//!    path's late frames read as the reserve's own, as before F-805; a
//!    restore moves the floor, so the reference goes with the leads, though
//!    it was read at the restored depth; and a kept rise check that proves
//!    a miss the shallow landings made ends it (F-817).
//!
//!    A stream of frames after idle (24 or 30 a second on the DELL) is no
//!    rest: the floor follows its readings. A skip is counted from the next
//!    target after the newest started frame's, so the refreshes a frame's own
//!    target already leaves empty count as skipped, on the plain and
//!    present-deadline paths (F-508); a frame moved on its acquire (rule 7)
//!    takes the skip whole, from its own target. And a rise check whose call
//!    at the ceiling, no longer on time, would move its frame past the edge is
//!    left for the next frame instead: the frame keeps its own target and
//!    lead. Left once, it is dropped by the next frame it would move so: a
//!    stream decided that late at every frame arms the check and drops it at
//!    the second such frame after each arming (re-arming takes the floor-rise
//!    rule's readings again), so none stays due, and a deeper path becomes the
//!    floor only through the [`FLOOR_SPAN`] window.
//! 5. **The lead is planned from the frame's predicted GPU end** (ADR-050,
//!    [`PacePlan::GpuEnd`], the default). The present call returns before
//!    the GPU is done, so a fixed lead serves one GPU cost. The host gives
//!    the pacer each frame's G-time as a later present finds it
//!    ([`Pacer::on_gpu_time`]); [`GpuTimes`] predicts the next frame's
//!    (g_hat), and the call goes at target − m' with m' = E + g_hat, held
//!    within [[`crate::PACED_RESERVE_MIN`], 3/4 T]: the frame's predicted
//!    GPU end lands E before its target. E is learned by the reserve
//!    ([`ReserveController::follow_end_lead`]) per display, drawables and
//!    path ([`Pacer::set_path`]: full screen is another surface), from
//!    misses judged on the GPU end; its first value puts the first frame
//!    planned with a prediction at [`crate::PACED_RESERVE_START`] (1.5 ms),
//!    the start a call lead had before. A frame is planned cold, at that
//!    start, with fewer than [`crate::GPU_KNOWN_MIN`] G-times known (after a
//!    display or path change they start again), and after idle: on the DELL
//!    a burst's first frame after a 2 s rest took the GPU 2.4 ms at the
//!    p90 against 0.79 ms in steady frames (the 2026-11-20 and -21 window
//!    runs). So a frame after idle whose G-time is predicted is led no
//!    shorter than its warm lead (F-508): on a window whose E + g_hat is
//!    above the start, the start alone would miss the latch. The judge
//!    reads the GPU end of each frame from its G-time, which in every
//!    steady frame of those runs was known before its reading; a late
//!    frame whose G-time is unknown at its reading, or ran
//!    [`crate::GPU_MISS_EXCESS`] past its prediction, is a GPU miss
//!    ([`Landing::GpuMiss`]): it moves nothing, and is not the display's for
//!    the floor-rise rule.
//!
//!    A window that wakes the GPU just before each planned frame (F-841,
//!    [`GpuPrewarm`]) tells the pacer which frames found it asleep
//!    ([`Warmth::Unwarmed`]): such a frame is led at the unwarmed frames'
//!    G-time, and planned again for a later refresh when that lead is past
//!    its start ([`Pacer::decide_with`]), a refresh repeated on the glass.
//!    When those repeats, with unwarmed frames read as GPU misses, come
//!    more than one in [`PREWARM_TRIP_SHARE`] of the frames planned with it
//!    on within [`PREWARM_TRIP_SPAN`] (F-831's bar for frames lost, and
//!    [`PREWARM_TRIP_REPEATS`] at the least), the pacer switches it off
//!    ([`Pacer::prewarm`], F-856), moves the warmed prediction to the
//!    unwarmed one, and switches it on again [`PREWARM_FIRST_GAP`] later,
//!    the wait doubled up to [`PREWARM_MAX_GAP`] while it keeps tripping.
//!    Under the bar it stays on: the lead it saves outweighs repeats that
//!    rare.
//!
//!    The other plans: [`PacePlan::Call`] calls at target − m, the reserve m
//!    learned per display and drawables from its misses (signed, starting
//!    at 1.5 ms and learned down to 0.5 ms at the least, from session 8's
//!    lead sweep; the evidence is on those constants), and
//!    [`PacePlan::OneSided`], the fallback, at m + max(0, g_hat − g_ref).
//!    [`Pacer::set_fixed_lead`] holds m, or E, for a measurement arm.
//!
//!    The reserve judges each frame against the floor. Until the first
//!    judged reading teaches the reserve its on-time phase, frames are
//!    called at the reserve's ceiling (3/4 T), so the first floor is read
//!    with the most lead the pacer gives: read with a lead below the
//!    display's need, the first floor would be a refresh too deep, and
//!    nothing would show it.
//!
//!    A frame presented more than [`IDLE_GAP_PERIODS`] refreshes after the one
//!    before it (in whole refreshes, rounded as the grid counts a gap: from
//!    eight and a half on) came after idle: where it lands is the display's
//!    idle path, which no m fixes and no stream of frames shares (on the DELL,
//!    10 s of frames 250 ms apart read that way took m from 1.5 to 3.66 ms, a
//!    step up for 10 minutes each). Once the key's phase is learned the
//!    reserve does not read it ([`Landing::Off`], as a queued frame); before
//!    that it does, so a window whose frames all come after idle still learns
//!    its phase and leaves the ceiling.
//! 6. **Drawables** ([`PaceDisplay::drawables`]): three on a fixed-rate
//!    display of 150 Hz or more, two elsewhere. The host applies it.
//! 7. **A drawable after the call** ([`Pacer::on_acquired`]). A frame
//!    that misses its latch keeps both drawables held one refresh longer,
//!    so the next frame's acquire returns only once the following latch
//!    frees one: on 2026-11-20's panel frames about 1.1 ms after that
//!    frame's own target (p05-p95 0.88-1.43 ms), whatever m was. Called
//!    then, the frame lands a refresh deep, and so do the frames behind it
//!    until the skip its reading asks for: on the panel a miss ran 4
//!    frames deep, the 3 after it calling 1.8-2.1 ms late, in four windows
//!    and on every arm (PACE-3's, the vsync probe, PACE-4's head; F-155).
//!    So a frame whose acquire returns more than
//!    [`crate::PACED_CALL_SLACK`] after its planned call moves at once to
//!    the first target whose call is still ahead (the next one), and is
//!    called there: the miss's repeat is the only one, and no frame runs
//!    deep behind it. The move drains as many targets of queue as it steps
//!    over, so a reading of a frame planned before the moved one asks for a
//!    skip only past those, and the frames planned before the moved one are
//!    judged as queued. A skip already due when the drawable comes is taken
//!    whole by the move, as [`Pacer::decide`] takes one. A late drawable
//!    right after a moved frame says that frame missed too: after
//!    [`MOVES_IN_A_ROW`] moves the frames keep their plans (late calls, a
//!    refresh deep, at full rate, as before rule 7) until a drawable comes
//!    in time, so a stretch where calls at target − m miss does not halve
//!    the rate. Only a held drawable moves a frame: the acquire must also
//!    have waited more than [`HELD_DRAWABLE_WAIT`]. A frame late from its
//!    own build (its work estimate undershot after a run of cheap frames;
//!    the drawable was free) is called late on its plan, as before rule 7:
//!    on plan 2's panel such calls ran 0.3-0.6 ms late and landed (1 repeat
//!    from 12 events), where moving them cost one each (15 from the same
//!    12).
//! 8. **The glass clock** ([`PaceStart::glass_ns`], F-449). The target is
//!    the latch; an on-time frame reaches the glass `floor · T` later. Each
//!    start carries that estimate, which the host's animations sample at,
//!    so what a frame shows is the instant it is seen. The offset after
//!    the target follows the floor by at most ⌈advance /
//!    [`GLASS_SLEW_DIV`]⌉ a frame (a floor change of a refresh is taken in
//!    8 frames, the sample clock running 7/8 to 9/8 as fast meanwhile), at
//!    once after idle, where nothing was sampled for longer than any floor
//!    change; it holds before a floor is read. [`Pacer::follow`] seeds it
//!    on the new grid (F-667): the old floor's refreshes (no deeper than its
//!    base) on a new rate, the depth last learned on a display seen before
//!    at that rate, on another one refresh (a low offset errs late, which
//!    keeps a present deadline's frame at or after it); onto the slots,
//!    which sample at their targets, 0. A seed below the held offset leaves
//!    the samples standing until the targets pass the last glass; one above
//!    it moves them forward once. The estimate never goes back. The pacer's
//!    judging never reads it (targets, calls, skips and readings stay on
//!    the target); a present deadline picks its target by it
//!    ([`Pacer::decide_for`]). Every deadline frame planned on a grid
//!    anchored at a presented time is at or after its time, with three
//!    exceptions. One, whatever the seed: a deadline frame planned on a
//!    grid with no presented time yet (the plan's `on_grid` false: at
//!    startup, and after a display, mode or rate change until the new
//!    grid's first presented time comes back) can reach the glass up to its
//!    call lead early, at most 3/4 of the new refresh (in kui-app's
//!    `paint_wakes`, 6.1 ms back onto a 120 Hz panel, 4.5 ms onto a 165 Hz
//!    display, 0.8 ms on a 120 to 165 Hz rise). Holding that call to its
//!    target would cost the frame up to 3/4 of a refresh of latency. Another,
//!    a fall (F-762): a frame that drains a refresh of queue the floor
//!    counted (a skip's or probe's, or a rule-7 move's when the frame ahead
//!    made its latch) lands a refresh shallower than the floor said. A moved
//!    frame's own picture is right (built at its unmoved stamp); a skip's or
//!    probe's frame, and the frames started before the drain's reading, carry
//!    the old offset and reach the glass a refresh before their stamps, and the
//!    ramp down keeps the next ones early by ⌈T/8⌉ less each: at most a refresh
//!    early, for at most the frames in flight plus [`GLASS_SLEW_DIV`]. The
//!    content steps two refreshes over the drain's one. The pacer cannot tell a
//!    draining move from a miss's when it moves (the reading comes two or three
//!    frames later), and stamping every move's frames as a drain would show
//!    content a refresh old after every miss. A third, a path back shallower:
//!    a frame that lands shallower than the floor it was stamped by (a path
//!    that came back shallower, or the DELL's shallower landing after an empty
//!    target) reaches the glass that many refreshes before its stamp, and,
//!    while the lead still makes the shallower latch, so do the frames after
//!    it until readings lower the floor; below the path's lowest, a guard
//!    run's [`FLOOR_DROP_READINGS`] readings, a run a frame after a planned
//!    repeat's gap opened ([`REPEAT_GUARD_READINGS`], F-841), a run a lone
//!    frame opened
//!    ([`LONE_GUARD_READINGS`], the lone frame's the first, F-806), or a lone
//!    run's (F-781, rule 4). On the DELL's landing that is one frame, two
//!    when a burst's next one lands shallow too; while a path back shallower
//!    is unread, a burst's first [`LONE_GUARD_READINGS`] frames, or the lone
//!    run's frames up to the lowering: at least [`LONE_DROP_READINGS`], and
//!    [`LONE_DROP_SPAN`]'s worth at a faster cadence (up to about 71 at 20
//!    Hz). A lone landing at the lowest between them starts the run again.
//!    A lowest brought back wrongly (F-805: a lone frame of a path that did
//!    come back shallower landing at the old depth) stamps frames a refresh
//!    deep until readings lower the floor again: in a stream, one frame; in
//!    a burst, its first [`LONE_GUARD_READINGS`]; while frames come alone,
//!    the lone run's.
//!
//! # The wait the host must use
//! Waiting is the host's. It waits for the instants the pacer gives
//! ([`PaceDecision::WaitUntil`], [`PaceStart::call_ns`]) with no spin longer
//! than [`PACE_MAX_SPIN`]: the link thread's deadlines
//! ([`crate::link_thread::LinkControl::arm_deadline`]: a stretch-aware park,
//! then a [`crate::link_thread::SPIN_TAIL`] spin), or a thread under the
//! time-constraint policy (a work interval) sleeping in `mach_wait_until`.
//! The V3' probe's wait (halving naps, then up to 1.4 ms of spin) burned
//! about 40 % of a core and must not ship. A call that wakes more than
//! [`crate::PACED_CALL_SLACK`] late is a cost miss, not m's.
//!
//! # Acceptance (the window proof of the host's wiring)
//! - Display sync is on, and no on-screen gap is under 0.9 T.
//! - At least 99 % of 1/T presents per second on every display.
//! - The DELL repeats no more refreshes a minute than V3' at 4.5 ms did in
//!   session 7 (64 a minute, the median of two runs); to be tightened once
//!   the repeats are attributed by cause.
//! - Call-to-glass is reported in refreshes, with no bar.

use std::num::NonZeroU64;
use std::time::Duration;

use crate::gpu_time::{
    GPU_REF_FRAMES, GPU_RISE_FRAMES, GPU_TIMES, GpuPrediction, GpuTimes, order_statistic,
};
use crate::presented_join::refreshes_after_target;
use crate::reserve::{
    GPU_MISS_EXCESS, GpuEndOutcome, Landing, PacePath, PresentedOutcome, ReserveController,
    ReserveKey, Scheduled,
};

/// The lowest rate, in Hz, at which a fixed-rate display takes three
/// drawables.
pub const FAST_FIXED_HZ: u64 = 150;

/// The period of [`FAST_FIXED_HZ`], rounded up: a period at or under it is
/// that fast.
const FAST_FIXED_PERIOD_NS: u64 = 1_000_000_000_u64.div_ceil(FAST_FIXED_HZ);

/// The highest rate, in Hz rounded to the nearest whole Hz, at which an
/// adaptive-rate display's GPU-end judge takes rank 1
/// ([`PaceDisplay::judge_rank`]): the 120 Hz ProMotion panel was measured
/// there.
pub const LEAST_RANK_ADAPTIVE_MAX_HZ: u64 = 120;

/// The highest rate, in Hz rounded to the nearest whole Hz, at which a
/// fixed-rate display's GPU-end judge takes rank 1
/// ([`PaceDisplay::judge_rank`]): the 75 Hz LG was measured there.
pub const LEAST_RANK_FIXED_MAX_HZ: u64 = 75;

/// The GPU-end judge's rank on every display faster than those
/// ([`PaceDisplay::judge_rank`]): measured on the 165 Hz DELL, and the
/// fallback for the rates no window has measured.
pub const FAST_JUDGE_RANK: u8 = 6;

/// The shortest period of a display at `hz` or less, its rate rounded to
/// the nearest whole Hz (one read at 120.4 Hz is a 120 Hz display, one at
/// 120.5 Hz a 121 Hz one): the first whole nanosecond above
/// 1 s / (`hz` + 0.5).
const fn least_rank_period_ns(hz: u64) -> u64 {
    2_000_000_000 / (2 * hz + 1) + 1
}

/// Presented frames tracked at once; a newer one gives up the oldest
/// (counted in [`PaceCounts::given_up`]).
pub const UNREAD_SLOTS: usize = 8;

/// The paths whose lowest floor a pacer keeps on one grid (rule 4): full
/// screen or not, on up to two work paths. A fifth path takes the oldest
/// slot.
const PATH_BASES: usize = 4;

/// The span of readings the floor is taken over. A longer gap between
/// readings, or a lone frame's reading, keeps the floor read before it
/// (rule 4 in the module docs).
pub const FLOOR_SPAN: Duration = Duration::from_secs(1);

/// Readings the floor can look back over (1 s at up to 256 Hz; 255 Hz
/// with a floor kept across a rest, rule 4).
pub const FLOOR_SLOTS: usize = 256;

/// Judged readings in a row at the same level above the floor that make
/// it the floor, once the rise's check agrees (rule 4 in the module docs).
pub const FLOOR_RISE_READINGS: u32 = 3;

/// Judged readings in a row below the path's lowest floor, from the first
/// frame planned after a skip or probe, that lower the floor: the shallow
/// guard's run (rule 4 in the module docs).
///
/// Lone frames have their own rule, [`LONE_DROP_READINGS`] readings over
/// [`LONE_DROP_SPAN`] (F-781). In the 2026-12-08 window run, one of the
/// DELL's nine early landings after a probe ran three frames or more; a
/// path that came back waits two readings.
pub const FLOOR_DROP_READINGS: u32 = 3;

/// The fewest lone readings in a row below the path's lowest floor that
/// lower the floor, once they also span [`LONE_DROP_SPAN`] (F-781, rule 4
/// in the module docs).
///
/// Ruled 2026-12-11 by the lone-count council (the review folder
/// `lane-p-lone-count-2026-12-11`: `RECONCILED.md`, from `fable.md` and
/// `opus.md`). The DELL lands a frame after an empty target a refresh
/// shallower about a quarter of the time. At 5, about one lone frame in
/// 1,364 lowers the floor falsely when those landings are independent (84
/// at 3), and one in about 94 when they run as the module's model has them
/// (22 at 3). Each reading over the guard's 3 costs a path back shallower
/// one more burst a refresh deep (about 83 frames, +6 ms each, in the
/// council's probe A2). A stopgap until the DELL's lone frames are read in
/// a window (F-807).
pub const LONE_DROP_READINGS: u32 = 5;

/// The least time from a lone run's first reading below the path's lowest
/// floor to its newest, on the presented clock, that lowers the floor
/// (F-781, rule 4 in the module docs).
///
/// It holds with [`LONE_DROP_READINGS`]: a run lowers the floor only with
/// both. A lone frame lowers the floor falsely as often at any cadence, so a
/// bare count lowers it falsely more often a second the faster lone frames
/// come, while each extra reading costs a real lowering less time. In the
/// lone-count council's whole-workload Sim, a 10 Hz ticker's bursts opened at
/// a false floor 26 % of the time under a bare 5 and 6.2 % under the span
/// (independent landings), 97 % and 6.6 % (in runs); the mean call lead of
/// their frames fell from 2.52 to 2.06 ms and from 3.27 to 2.03 ms (1.77 ms
/// with the landings all at the path). The span binds from about 1.14 Hz: 8
/// readings on a 2 Hz caret, 15 at 4 Hz, 36 at 10 Hz, 71 at 20 Hz.
pub const LONE_DROP_SPAN: Duration = Duration::from_millis(3_500);

/// Readings in a row below the path's lowest floor that lower the floor
/// when the first is a lone frame's: the guard's run that frame opens
/// (F-806, rule 4 in the module docs).
///
/// A burst's lone first frame, held at the lowest, left the burst's next
/// frame unguarded: below the lowest, it lowered the floor at once, about
/// every 10 to 17 bursts in the Sim at any lone count. Ruled 2026-12-11 by
/// the F-805/F-806 council (the review folder `lane-p-f805-f806-2026-12-11`,
/// `RECONCILED.md`): in the Sim's model of the DELL's runs of shallow
/// landings, 5 lowered the floor falsely 1.8 to 5.0 times per 100 short
/// bursts where the guard's 3 did 5.8 to 10.1, with 0.43 to 0.56 repeated
/// refreshes a burst against 0.68 to 1.08. A path that came back shallower,
/// read this way, waits four frames after the lone one (rule 8).
pub const LONE_GUARD_READINGS: u32 = 5;

/// Readings in a row below the path's lowest floor that lower the floor
/// when the first is the frame's after a planned repeat's gap (planned
/// again for an unwarmed lead, or the frame right after it with a target
/// empty before it): the guard's run it opens (F-841, rule 4 in the module
/// docs).
///
/// A frame whose GPU starts unwarmed, its longer lead past its start, is
/// planned again for the next refresh and leaves the target before it
/// empty: one repeat a run of unwarmed frames, far more often than skips
/// and probes come. The DELL lands the frame after an empty target a
/// refresh shallower about a quarter of the time, and the next one so
/// about half the time after a shallow one (the module's model of the
/// 2026-12-08 window run): `n` such landings in a row, which lower the
/// floor falsely under a run of `n`, come about once in `4 * 2^(n - 1)`
/// repeats (16 at the guard's 3, 8,192 at 12), and each false lowering
/// holds the floor below the path for tens of frames (13 to 43 in the
/// Sim). Ruled 2026-12-12 (F-841's pacer rulings, (a)): held to F-831's
/// 0.1 % bar. With every 16th frame unwarmed in the Sim, the guard's 3
/// held the floor below the path's 2 for 4.3 to 26.6 % of 3,200 frames on
/// each of 40 seeds (11.6 % in all); 10 lowered it falsely on one seed of
/// 12 (43 frames), and 11, 12 and 14 on none of 40. Expected below the
/// path: 0.04 to 0.13 % of frames at 10, 0.01 to 0.03 % at 12 with a
/// repeat every 16 frames (under the bar while repeats come 6 frames apart
/// or more), the margin kept against a model read from one window run
/// (F-807 reads the DELL's runs). Through the window run's misses too (its
/// holds replayed, 128 replays), the floor stood at 1 for 0.084 % of the
/// readings, 0.026 % with no unwarmed frames. A path that came back
/// shallower, read in such a run, waits eleven frames after the run's
/// first (rule 8): rare, as it needs the path to change on a repeat or the
/// frame after it.
pub const REPEAT_GUARD_READINGS: u32 = 12;

const _: () = assert!(
    1 < FLOOR_DROP_READINGS
        && FLOOR_DROP_READINGS < LONE_GUARD_READINGS
        && LONE_GUARD_READINGS < REPEAT_GUARD_READINGS,
    "the guard's runs: a skip's, a lone frame's, a planned repeat's"
);

/// Steady readings in a row at a lowest a reading lowered that confirm it
/// (F-805, rule 4 in the module docs): until then, a reading against it
/// brings back the lowest before it.
///
/// Each is judged and clean, at the floor with the floor at the new lowest,
/// and not the first judged after a skip or probe (the frame the DELL lands
/// a refresh shallow, as it does the rise check's, which confirms nothing).
/// A frame after idle, or one the shallow guard holds, neither counts nor
/// ends the count, so it carries across bursts. Ruled 2026-12-11 by the
/// F-805/F-806 council (`lane-p-f805-f806-2026-12-11`, `RECONCILED.md`): in
/// the Sim's model of the DELL's runs of shallow landings, 3 confirmed 0.8
/// to 1.8 false lowerings per 100 short bursts and 8 none; at 16, bursts of
/// 30 ms never confirmed a real one.
pub const LOWEST_CONFIRM_READINGS: u32 = 8;

/// The wait, on the presented clock, before the first probe of a floor
/// above the path's lowest (rule 4 in the module docs): a quarter of
/// [`FLOOR_SPAN`].
pub const PROBE_FIRST_GAP: Duration = Duration::from_millis(250);

/// Probes in a row that change nothing before a floor is the path's lowest.
///
/// They test a floor above the path's lowest (rule 4 in the module docs):
/// [`PROBE_FIRST_GAP`] after the floor got there, then twice that later. A
/// probe already due when the floor got there runs at it and is the first.
pub const LADDER_PROBES: u32 = 2;

/// The wait before a lowest's first recheck.
///
/// The lowest is one the ladder set, one a lower reading set after it (a
/// re-arm), or one brought back over a lowering not confirmed (armed for
/// one recheck, rule 4); in full screen, a lowest above 0 no led frame has
/// tested waits [`FULL_SCREEN_RECHECK_FIRST_GAP`] instead (F-1078). Each
/// recheck, read unchanged or inconclusive,
/// doubles the wait for the next, up to [`RECHECK_MAX_GAP`]: 4, 8, 16, 32
/// and 64 s, then 64 s.
///
/// A lowest the ladder set is rechecked until two rechecks read it
/// unchanged with no re-arm between (rule 4 in the module docs): a floor
/// the ladder kept because a miss hid both its probes' drains, or a path
/// that came back shallower in the meantime, costs a refresh a frame until
/// the recheck, not until idle. The first that reads the path unchanged
/// runs once more; the second ends the rechecks until something re-arms
/// them. An inconclusive one (a late landing, or a run below the lowest
/// the shallow guard drops) is no verdict: it keeps an unchanged one
/// before it, and the recheck runs again after the next steady reading at
/// the lowest. A miss or hold of one refresh on the recheck's own frame,
/// with the path back a refresh shallower, lands that frame at the
/// lowest: it reads unchanged, and only the next recheck can find the
/// path.
pub const RECHECK_FIRST_GAP: Duration = Duration::from_secs(4);

/// The longest wait before a recheck runs again (rule 4 in the module
/// docs): every recheck, read unchanged or inconclusive, doubles the wait
/// for the next, from [`RECHECK_FIRST_GAP`], up to this.
///
/// An inconclusive recheck is a repeat with no verdict, and nothing else
/// bounds how often one comes: a display whose first frame after an empty
/// target lands early most of the time (the DELL's quirk, stronger) would
/// drop every recheck's run and repeat a refresh every
/// [`RECHECK_FIRST_GAP`] for as long as frames run. Doubled, it repeats
/// one every 64 s, and it goes on doing so for as long as frames run: this
/// is a chosen cap, not an end (kept at the 2026-12-10 ruling over stopping
/// after some number at the cap). It costs only while frames run, so an
/// idle app still renders nothing. A recheck read unchanged doubles the
/// wait for the next too (the one that confirms it); every re-arm (a lower
/// reading, a lowest the ladder sets again, a lowest brought back over a
/// lowering with its recheck done or none, a new grid or pacer) starts the
/// wait from [`RECHECK_FIRST_GAP`] again.
pub const RECHECK_MAX_GAP: Duration = Duration::from_secs(64);

/// The wait before the first recheck of an untested full-screen lowest
/// above 0 (rule 4 in the module docs, F-1078).
///
/// Such a lowest is one the startup probes left, or one a reading lowered,
/// or one a full-screen path takes back on its return. A full-screen path on the panel is direct about half the time and
/// composited the rest, decided per entry: a direct path whose first
/// frames land a refresh deep (a GPU-time spike as they start, or E below
/// the latch edge) keeps that refresh, and the 2026-12-11 runs kept it for
/// 17 s, at about twice the call-to-glass time, until a disturbance moved
/// the floor. Each recheck after the first doubles the wait, from this up
/// to [`RECHECK_MAX_GAP`]: 1, 2, 4 ... 64 s. A lowest the ladder sets, or
/// one brought back over a lowering not confirmed, waits
/// [`RECHECK_FIRST_GAP`] on every path, as before: on a display that lands
/// a refresh shallow after an empty target (the DELL), each recheck is a
/// chance of a false lowering.
pub const FULL_SCREEN_RECHECK_FIRST_GAP: Duration = Duration::from_secs(1);

/// Presented gaps the grid learns its period from (the newest ones).
pub const GRID_SAMPLES: usize = 64;

/// The longest presented gap, in periods, the grid learns from.
pub const GRID_MAX_GAP_PERIODS: u64 = 8;

/// The presented gap, in periods, above which a frame came after idle and
/// the reserve does not read it (rule 5 in the module docs). The gap is
/// counted in whole periods, rounded as [`PresentedGrid::observe`] counts
/// one, so the grid's longest stream gap is the reserve's too.
///
/// The grid's own limit on one stream of frames. A steady stream's largest
/// presented gap is a held frame's or a skip's: under 8 in every steady
/// case the tests drive, at most 3
/// (`the_idle_gap_is_above_every_steady_gap`). A quarter second of idle is
/// 18.7 periods on the slowest display (75 Hz), 30 on a 120 Hz panel and
/// 41 at 165 Hz; a pause of 8 periods is 107, 67 and 48 ms there.
pub const IDLE_GAP_PERIODS: u64 = GRID_MAX_GAP_PERIODS;

/// The longest spin the host's wait may use (see the module docs).
pub const PACE_MAX_SPIN: Duration = Duration::from_micros(250);

/// How much longer than the warmed prediction an unwarmed frame's G-time
/// is planned, until its own are known (F-841).
///
/// It holds until [`crate::GPU_KNOWN_MIN`] unwarmed G-times
/// ([`Warmth::Unwarmed`]) are known: the p90 of the GPU's late start read
/// in a presenting window on the built-in panel (1.24 ms; p50 0.88 ms).
pub const UNWARMED_GPU_PRIOR: Duration = Duration::from_micros(1_250);

/// The fewest repeats within [`PREWARM_TRIP_SPAN`] that switch the
/// pre-warm off (F-856, [`Pacer::prewarm`]).
///
/// Whatever their share of the frames ([`PREWARM_TRIP_SHARE`]): a window
/// that plans few frames does not lose the pre-warm to three.
///
/// What is counted is the cost itself, a refresh repeated on the glass:
/// an unwarmed frame planned again for its longer lead
/// ([`PaceCounts::unwarmed_replans`]), or one read as a GPU miss
/// ([`PaceCounts::unwarmed_gpu_misses`]). Not the unwarmed frames: a run of
/// them is planned again once, at its first, so the cost comes at each
/// switch from a warmed frame to an unwarmed one. In the pacing model
/// (late start 0.9 ms) one warmed frame in 32 cost 50 to 65 repeats in
/// 2,000 frames told, against 0 to 2 not told, and one unwarmed frame in 16
/// cost one repeat each. A share of warmed frames would not bound it: the
/// switches run about w(1 - w) a frame for a warmed share w, up to a tenth
/// of the frames at 90 %. Pre-registered (lane P, 2026-12-13) as the whole
/// rule, four in a minute; the manager's ruling after the pricing run
/// (council: the lead given up) made it the floor under the share.
pub const PREWARM_TRIP_REPEATS: usize = 4;

/// The share of the frames the pre-warm's repeats may cost (F-856).
///
/// More than one counted repeat in this many frames planned with it on
/// within [`PREWARM_TRIP_SPAN`] switches it off.
///
/// F-831's bar, 0.1 %, the frames a window may lose: about 7.2 repeats a
/// minute at 120 Hz and 9.9 at 165 Hz, counted from the frames the window
/// planned in the span (its frame ids), not from a refresh rate. The frames
/// planned while a trip holds it off are not counted: none could repeat
/// (manager ruling 2026-12-13 (A)). Switched
/// off, every frame is led the GPU's late start (0.9 ms in the pricing
/// run's model); a pre-warm whose repeats stay under the bar keeps that
/// lead. Judged at a repeat, the span ends on it: the share counts the ones
/// before it, so a steady stream at the bar is not tripped by the count
/// taking both ends. One warmed frame in 32 trips it at its fourth repeat
/// in a window's first minute, and later at the share's count (about 9 at
/// 120 Hz and 11 at 165 Hz, 2 to 3 s) when it was on through the span; a
/// steady one unwarmed frame in
/// 1,024 stays on. Repeats that come at random are judged at each: a
/// stream at the bar trips within a few, one at half of it about every
/// 8 minutes, for a first gap. Set by the manager's ruling (2026-12-13) to
/// F-831's bar, not fitted to the pricing run.
pub const PREWARM_TRIP_SHARE: u64 = 1_000;

/// The span the repeats are counted over (F-856).
pub const PREWARM_TRIP_SPAN: Duration = Duration::from_mins(1);

/// How long the pre-warm stays off after its first trip (F-856).
///
/// As [`RECHECK_FIRST_GAP`] waits: a pre-warm that cannot warm costs little,
/// and one a passing cause stopped (a burst, a display move) comes back
/// soon. A trip within [`PREWARM_TRIP_SPAN`] of the re-arm doubles the
/// wait, up to [`PREWARM_MAX_GAP`]; a re-arm that lasts the span starts it
/// from here again. The repeats counted before a trip stay counted through
/// it, so after the shorter waits a re-arm that fails trips again at its
/// first repeat or so. After the waits near the span, those have left it,
/// and it takes four: the frames planned in a wait do not count in the
/// share. Back on, the warmed prediction still holds the G-times of the
/// frames that slept, so the unwarmed frames' excess over it is learned
/// short at first, and some of them land as GPU misses until it is
/// learned again: counted, they end a failing re-arm as its repeats do.
pub const PREWARM_FIRST_GAP: Duration = Duration::from_secs(4);

/// The longest the pre-warm stays off (F-856).
///
/// As [`RECHECK_MAX_GAP`] caps a recheck's wait: a pre-warm that mostly
/// misses then costs four repeats every 64 s and a few while frames run
/// through the re-arm (a window idle for about a span after it, up to 7 at
/// 165 Hz: the wait's frames are read as spread evenly over it and what
/// came after), and only while frames run. One that never warms is never
/// switched off: a run of unwarmed frames is planned again once, at its
/// first, so it costs one repeat, and power.
pub const PREWARM_MAX_GAP: Duration = Duration::from_secs(64);

const PREWARM_TRIP_SPAN_NS: u64 = PREWARM_TRIP_SPAN.as_nanos() as u64;
const PREWARM_FIRST_GAP_NS: u64 = PREWARM_FIRST_GAP.as_nanos() as u64;
/// The newest counted repeats the gate keeps: 32 within the span are more
/// than one in [`PREWARM_TRIP_SHARE`] of the frames planned in it up to
/// 516 frames a second, so a full ring within the span trips.
const PREWARM_RING: usize = 32;
const _: () = assert!(PREWARM_TRIP_REPEATS <= PREWARM_RING && PREWARM_RING <= u8::MAX as usize);
/// The doublings that take [`PREWARM_FIRST_GAP`] to [`PREWARM_MAX_GAP`].
const PREWARM_DOUBLINGS: u8 =
    (PREWARM_MAX_GAP.as_nanos() as u64 / PREWARM_FIRST_GAP_NS).ilog2() as u8;
const _: () =
    assert!(PREWARM_FIRST_GAP_NS << PREWARM_DOUBLINGS == PREWARM_MAX_GAP.as_nanos() as u64);

const FLOOR_SPAN_NS: u64 = FLOOR_SPAN.as_nanos() as u64;
/// How old a full-screen lowering to 0's newest depth-0 reading is when
/// a skip's frame keeps it alive ([`Pacer::keep_alive_due`], F-1078): half
/// the floor window's span, so a keep-alive that lands deeper leaves the
/// next skip's frame time to try before the window ages the reading out.
const KEEP_ALIVE_AGE_NS: u64 = FLOOR_SPAN_NS / 2;
/// Length of one bucket for the floor-0 late-share guard.
const FLOOR0_LATE_BUCKET_NS: u64 = FLOOR_SPAN_NS;
/// Fewest readings in a bucket for the floor-0 late-share guard to judge it.
const FLOOR0_LATE_MIN_FRAMES: u16 = 10;
/// Consecutive high-late seconds with E not rising before floor 0 rises to 1.
const FLOOR0_LATE_FROZEN_SECS: u8 = 2;
/// Consecutive high-late seconds (even while E climbs) that bound slow creep
/// at floor 0 before raising floor 0 to 1.
const FLOOR0_LATE_CREEP_SECS: u8 = 16;
const LONE_DROP_SPAN_NS: u64 = LONE_DROP_SPAN.as_nanos() as u64;
const PROBE_FIRST_GAP_NS: u64 = PROBE_FIRST_GAP.as_nanos() as u64;
/// The ladder's gap once [`LADDER_PROBES`] probes have doubled it.
const LADDER_DONE_GAP_NS: u64 = PROBE_FIRST_GAP_NS << LADDER_PROBES;
const RECHECK_FIRST_GAP_NS: u64 = RECHECK_FIRST_GAP.as_nanos() as u64;
/// The doublings that take [`RECHECK_FIRST_GAP`] to [`RECHECK_MAX_GAP`].
const RECHECK_DOUBLINGS: u8 =
    (RECHECK_MAX_GAP.as_nanos() as u64 / RECHECK_FIRST_GAP_NS).ilog2() as u8;
const _: () =
    assert!(RECHECK_FIRST_GAP_NS << RECHECK_DOUBLINGS == RECHECK_MAX_GAP.as_nanos() as u64);
const FULL_SCREEN_RECHECK_FIRST_GAP_NS: u64 = FULL_SCREEN_RECHECK_FIRST_GAP.as_nanos() as u64;
/// The doublings that take [`FULL_SCREEN_RECHECK_FIRST_GAP`] to
/// [`RECHECK_MAX_GAP`].
const FULL_SCREEN_RECHECK_DOUBLINGS: u8 =
    (RECHECK_MAX_GAP.as_nanos() as u64 / FULL_SCREEN_RECHECK_FIRST_GAP_NS).ilog2() as u8;
const _: () = assert!(
    FULL_SCREEN_RECHECK_FIRST_GAP_NS << FULL_SCREEN_RECHECK_DOUBLINGS
        == RECHECK_MAX_GAP.as_nanos() as u64
);
/// The doublings from [`FULL_SCREEN_RECHECK_FIRST_GAP`] to
/// [`RECHECK_FIRST_GAP`]: a full-screen recheck brought back as one the
/// ladder set keeps its wait with that many fewer.
const FAST_TO_SLOW_DOUBLINGS: u8 = FULL_SCREEN_RECHECK_DOUBLINGS - RECHECK_DOUBLINGS;
const _: () =
    assert!(FULL_SCREEN_RECHECK_FIRST_GAP_NS << FAST_TO_SLOW_DOUBLINGS == RECHECK_FIRST_GAP_NS);
/// The least a recheck's frame's GPU end may come before its target for
/// its landing to read the path ([`crate::PACED_RESERVE_MIN`], the least
/// m): later, the GPU decides where it lands (F-1078).
const RECHECK_GPU_ROOM_NS: u64 = crate::PACED_RESERVE_MIN.as_nanos() as u64;
const PACE_MAX_SPIN_NS: u64 = PACE_MAX_SPIN.as_nanos() as u64;
const UNWARMED_GPU_PRIOR_NS: u64 = UNWARMED_GPU_PRIOR.as_nanos() as u64;
const PACED_CALL_SLACK_NS: u64 = crate::PACED_CALL_SLACK.as_nanos() as u64;
const GPU_MISS_EXCESS_NS: u64 = GPU_MISS_EXCESS.as_nanos() as u64;

/// Frames in a row the pacer moves on their acquire (rule 7).
///
/// A frame whose drawable comes late right after a moved frame says the
/// moved frame missed too: calls at target − m are missing, and moving every
/// frame would halve the rate. After this many the pacer keeps the plans
/// (calls late, a refresh deep, at full rate, drained by a reading's skip)
/// until a drawable comes in time.
pub const MOVES_IN_A_ROW: u32 = 2;

/// How long an acquire must wait for its drawable for the pacer to read the
/// drawable as held (rule 7).
///
/// A frame whose acquire returns after its planned call with a shorter wait
/// is late from its own build (its work estimate undershot, F-164), not from
/// a held drawable: it is called late, and keeps its plan. On plan 2's panel
/// such waits were under 0.11 ms at the p50 and held ones 2.1 ms.
pub const HELD_DRAWABLE_WAIT: Duration = Duration::from_micros(300);

const HELD_DRAWABLE_WAIT_NS: u64 = HELD_DRAWABLE_WAIT.as_nanos() as u64;

/// How fast the glass offset follows the floor (F-449): each started frame
/// moves it by at most its target's advance over the previous started
/// frame's, divided by this and rounded up.
///
/// So while the offset moves, the frames' sample time advances by 7/8 to
/// 9/8 of their targets' advance: a running ease changes speed by at most
/// 12.5 %, and a floor change of one refresh is taken in 8 frames (67 ms at
/// 120 Hz). Rounded up, a refresh's change takes 8 frames, not 9
/// (`8_333_333 / 8 · 8` is short of the period). The slew makes no drawn
/// value jump; the targets do: a skip, a probe or a rule-7 move steps the
/// content by the targets it passes (after a miss, catching up the refresh
/// the glass repeated; after a drain, a refresh ahead of the glass: rule
/// 8's fall), and [`Pacer::follow`] seeds the offset at a display or rate
/// change.
pub const GLASS_SLEW_DIV: u64 = 8;

/// How a display refreshes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefreshKind {
    /// At one rate (the 165 Hz DELL, the 75 Hz LG).
    Fixed,
    /// At a rate the system may lower (ProMotion: the built-in panel).
    Adaptive,
}

/// How the pacer places each frame's present call (rule 5 in the module
/// docs; ADR-050).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PacePlan {
    /// From the frame's predicted GPU end (the default): the call lead is
    /// m' = E + g_hat, so the GPU's predicted end lands E before the
    /// target; E is learned per (display, frame latency, path).
    #[default]
    GpuEnd,
    /// At target − m, with m learned per (display, frame latency): the plan
    /// before ADR-050, and the measurement arms' fixed m.
    Call,
    /// The fallback (ADR-050, "Alternatives"): m' = m + max(0, g_hat −
    /// g_ref), m learned as [`PacePlan::Call`]'s and g_ref a slow baseline
    /// ([`crate::GPU_REF_FRAMES`]). It never calls later than m.
    OneSided,
}

/// The display a window is on, as the host reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaceDisplay {
    /// The display's system id (`CGDirectDisplayID`).
    pub id: u32,
    /// Its native period T in ns (`minimumRefreshInterval`).
    pub period_ns: u64,
    pub kind: RefreshKind,
}

impl PaceDisplay {
    /// Whether it refreshes at one rate of [`FAST_FIXED_HZ`] or more.
    pub const fn fast_fixed(&self) -> bool {
        matches!(self.kind, RefreshKind::Fixed)
            && self.period_ns > 0
            && self.period_ns <= FAST_FIXED_PERIOD_NS
    }

    /// The drawables the host gives the window's layer: three on a fast
    /// fixed-rate display, two elsewhere.
    ///
    /// Session 7: with two, the one-pending gate could not hold 165/s on the
    /// DELL; with three it held 99.3 % of 1/T. The LG and the panel held
    /// 99.3 % or more with two, and a third is one more queued refresh.
    pub const fn drawables(&self) -> u32 {
        if self.fast_fixed() { 3 } else { 2 }
    }

    /// The GPU-end judge's rank on this display (F-281, the manager's
    /// ruling of 2026-11-23): 1, the least clean lead, on an adaptive-rate
    /// display at up to [`LEAST_RANK_ADAPTIVE_MAX_HZ`] and a fixed-rate one
    /// at up to [`LEAST_RANK_FIXED_MAX_HZ`]; [`FAST_JUDGE_RANK`] on every
    /// faster one, and on one whose period is unknown. Read from the
    /// display's kind and period only, never its id: a window that moves,
    /// or a display whose mode changes, takes the rank of what it is on
    /// ([`Pacer::follow`]).
    ///
    /// Measured (re-run B, reader v2, 2026-11-23), against the v2 pacer:
    /// - the 120 Hz panel at rank 1: 0.33 x the v2 pacer's misses and
    ///   190 µs less call-to-glass. Rank 6 saved 1.2 misses per 1,000
    ///   frames there for 176 µs more;
    /// - the 75 Hz LG at rank 1: 0 and 0.5 misses per 1,000;
    /// - the 165 Hz DELL at rank 6, with three drawables: 0.81 x the v2
    ///   pacer's misses and 36 µs less call-to-glass, where rank 1 had
    ///   2.8 x and 65 µs more. Its floor guard never cleared: re-run B read
    ///   it RE-RUN, and the top-up was UNJUDGEABLE when the v2 pacer, the
    ///   reference, ran a refresh deep (F-303). The DELL takes rank 6 as
    ///   every fast fixed display does.
    ///
    /// Never measured:
    /// - the slower rates other than the anchors (60 Hz either kind, 90 Hz
    ///   adaptive): rank 1, a longer period than a measured rank-1 display;
    /// - fixed rates from 76 to 164 Hz (120, 144 Hz) and above 165 Hz
    ///   (240 Hz), and adaptive rates above 120 Hz (variable-rate
    ///   externals): rank 6, the rank with fewer misses wherever both were
    ///   measured, at the cost of up to about 0.18 ms of later glass where
    ///   rank 1 would have held. The fixed rates under [`FAST_FIXED_HZ`]
    ///   run rank 6 with two drawables, a pair no window has run.
    pub const fn judge_rank(&self) -> u8 {
        let least_rank_min_period_ns = match self.kind {
            RefreshKind::Adaptive => least_rank_period_ns(LEAST_RANK_ADAPTIVE_MAX_HZ),
            RefreshKind::Fixed => least_rank_period_ns(LEAST_RANK_FIXED_MAX_HZ),
        };
        if self.period_ns >= least_rank_min_period_ns {
            1
        } else {
            FAST_JUDGE_RANK
        }
    }
}

/// A frame to start now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaceStart {
    /// The refresh its present call aims at (the latch): the frame reaches
    /// the glass the floor's refreshes later, at [`Self::glass_ns`].
    pub target_ns: u64,
    /// When the frame is expected on the glass, which its animations sample
    /// at (F-449): its target plus an offset that follows the floor's
    /// `floor · T`. A floor change moves the offset by at most
    /// ⌈advance / [`GLASS_SLEW_DIV`]⌉ a frame, `advance` being the target's
    /// over the previous started frame's, and a frame after idle takes the
    /// floor's at once; before a floor is read the offset holds: 0 on a new
    /// window, and on a new grid the one [`Pacer::follow`] seeds (0 on the
    /// slots). It never goes back: a seed below the offset held before the
    /// change leaves it standing until the targets pass it (a guard does
    /// the same for a target before the newest started frame's, which the
    /// pacer does not plan).
    /// A rule-7 move ([`Pacer::on_acquired`]) moves it with the target, as
    /// if the move cost the glass a refresh; one that drains a refresh of
    /// queue instead lands at the glass it had (rule 8's fall).
    pub glass_ns: u64,
    /// When its present call goes: target − m. Hold the call until then.
    pub call_ns: u64,
    /// The call lead m it is scheduled with, signed (on the GPU-end plan
    /// m' = E + g_hat within the bounds).
    pub reserve_ns: i64,
    /// The grid's period.
    pub period_ns: u64,
    /// The GPU-end plan's margin E it was planned with; `None` on the
    /// other plans, and before E is anchored.
    pub margin_ns: Option<i64>,
    /// The GPU time predicted for it when it was planned
    /// ([`GpuTimes::predict_ns`]), on every plan; `None` while fewer than
    /// [`crate::GPU_KNOWN_MIN`] were known. On the GPU-end plan a lead held
    /// at the ceiling (the phase not yet learned) did not use it; a cold
    /// frame's did when its warm lead E + g_hat was the longer (F-508
    /// council C-2).
    pub gpu_predicted_ns: Option<u64>,
    /// The GPU-end plan held its lead, so its landing moves nothing: at a
    /// call bound, at the ceiling (the phase not yet learned), or cold (a
    /// frame after idle, or one with no prediction) at the start, or, with
    /// a prediction, at its warm lead E + g_hat when that is longer (F-508
    /// council C-2). A rise check's frame and a recheck's are held too.
    /// The exception: a reserve miss of a lead held at the call minimum
    /// steps E up ([`crate::Scheduled::held_at_minimum`]).
    pub lead_held: bool,
}

/// What the host does next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaceDecision {
    /// Start a frame now.
    Start(PaceStart),
    /// Nothing starts before this instant; decide again then.
    WaitUntil(u64),
    /// The started frame's present call is not made yet
    /// ([`Pacer::on_present_called`], or [`Pacer::abandon`]).
    WaitForPresent,
    /// No display yet ([`Pacer::follow`]).
    NoDisplay,
}

/// Whether a frame's GPU work reaches a GPU already awake (F-841): what
/// the window loop tells [`Pacer::decide_with`] at each decide.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Warmth {
    /// Awake: the window woke the GPU just before the frame, or the GPU is
    /// still busy with the window's previous frame, or nothing on the
    /// window wakes it (then the GPU's late start is in every frame's
    /// G-time, and so in the prediction). Planned as every frame is.
    #[default]
    Warm,
    /// Asleep: the window wakes the GPU before its frames, and missed this
    /// one, so its work waits for the GPU to wake. The GPU-end plan leads
    /// it at the G-time of such frames ([`Pacer::decide_with`]), and its
    /// own G-time joins theirs, not the warmed frames' prediction (bar a
    /// stream with no warmed frame, [`Pacer::on_gpu_time`]).
    Unwarmed,
}

/// Whether a window wakes the GPU just before each frame its pacer plans
/// (F-841): off by default.
///
/// On, the host wakes it only for a frame the pacer planned, never for an
/// unpaced or covered window. It has no effect where the GPU queue is not
/// Metal, and is off in Low Power Mode. [`Pacer::set_prewarm`] takes this
/// switch, and [`Pacer::prewarm`] says per planned frame whether to wake
/// the GPU (off for a while when its unwarmed frames cost repeats, F-856).
///
/// Off by default until its gain in a presenting window is read and a
/// known fault is fixed: while on, a frame planned again can be told warm
/// for a wake committed for its old start (F-877). The default may then
/// turn on (F-878).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuPrewarm {
    /// Wake the GPU ahead of each planned frame.
    On,
    /// Never: every frame is planned with the GPU's late start in it.
    #[default]
    Off,
}

/// One reading of a tracked frame, as the pacer read it. The default is one
/// on time at floor 0 that the reserve did not read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PaceReading {
    /// Refreshes after its target the frame reached the glass.
    pub late: i64,
    /// The floor after it; for a frame planned on a path the window has
    /// since left, the floor as it was (the old path's until a frame planned
    /// on the new one is read, or its own lateness with none).
    pub floor: i64,
    /// How the reserve read it: [`Landing::Off`] for a frame it does not
    /// read: one queued behind a late one (planned before the skip that
    /// drains it), one presented after idle once the reserve has a phase,
    /// and one planned on a path the window has since left. A rise check's
    /// frame and a recheck's, which it does not read either, are judged by
    /// the pacer as it would judge them.
    pub landing: Landing,
    /// Its G-time ([`Pacer::on_gpu_time`]), when it was known at the
    /// reading.
    pub gpu_ns: Option<u64>,
    /// Its GPU end as the judge read it: its submit's return
    /// ([`Pacer::on_present_called`]) plus `gpu_ns`, on the stamp clock.
    pub gpu_end_ns: Option<u64>,
    /// What the pacer read it with.
    #[cfg(feature = "metrics")]
    pub context: ReadingContext,
}

/// What the pacer read a frame with ([`PaceReading::context`]).
///
/// How the frame was planned, and where its path's lowest floor and that
/// floor's recheck stood as the reading found them, before it moved them
/// (rule 4). With each reading's lateness and presented time it says which
/// branch of the lone-frame rule a lone reading took, so that rule can be
/// run again over a recorded stream with other constants (F-807).
#[cfg(feature = "metrics")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadingContext {
    /// Planned after idle: no queue was in front of it.
    pub after_idle: bool,
    /// What its call lead was planned for.
    pub lead: LeadCause,
    /// The lowest floor read on its path. `None` until that path's startup
    /// probes end, and for a frame planned on a path the window has since
    /// left, which no floor reads.
    pub lowest: Option<i64>,
    /// Where the recheck of that lowest stood; `None` with none, and for a
    /// frame planned on a path since left.
    pub recheck: Option<RecheckState>,
    /// While that lowest is one a reading lowered and none has confirmed
    /// yet: the lowest it stands in for, which a reading against it brings
    /// back, and where that one's recheck stood then. Lowered again before
    /// either, it is still the first lowering's. `None` for a frame planned
    /// on a path since left.
    pub unconfirmed: Option<(i64, Option<RecheckState>)>,
}

/// What a frame's call lead was planned for ([`ReadingContext::lead`]): the
/// first of these that holds.
#[cfg(feature = "metrics")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LeadCause {
    /// A floor rise's check: called at the ceiling.
    Check,
    /// One of a recheck's three frames, led deep.
    Recheck,
    /// A full-screen lowering to 0's keep-alive, led deep (F-1078).
    KeepAlive,
    /// Started with its GPU unwarmed ([`Warmth::Unwarmed`]) while the pacer
    /// leads such frames: at their G-time where that is longer than the
    /// lead it had. A frame for a present deadline, and one led as long
    /// already, kept theirs.
    Unwarmed,
    /// After idle, on a plan that leads such a frame apart (all but
    /// [`PacePlan::Call`]): the plan as it stands at the reading, so a frame
    /// in flight through a [`Pacer::set_plan`] is named by the new one.
    AfterIdle,
    /// None of those: the steady frame's lead.
    #[default]
    Warm,
}

/// Where the recheck of a path's lowest floor stands
/// ([`ReadingContext::recheck`], rule 4).
#[cfg(feature = "metrics")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecheckState {
    /// Waiting until it is due.
    Armed {
        /// Read unchanged once already, or armed for one only: reading the
        /// path unchanged, it ends the rechecks.
        last: bool,
    },
    /// Its frames are in flight.
    Running {
        /// As it was armed.
        last: bool,
    },
    /// Ended: no more until something arms it again.
    Done,
}

/// The pacer's counts since it was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PaceCounts {
    /// Skips decided, each after a judged reading above the floor.
    pub skips: u64,
    /// Targets those skips step over.
    pub skipped_targets: u64,
    /// Probes decided: one-target skips that test whether the floor is a
    /// queue (rule 4), the one that confirms the startup's floor included.
    /// `skipped_targets + probes` less `dropped_after_idle` is not the
    /// repeats the pacer chose: a skip or probe is counted whole when it is
    /// decided, and the refreshes a frame's own target already leaves empty
    /// count among its targets (the skip moves the frame by the rest only,
    /// rule 4), so a gapped stream reads more; and a skip dropped after
    /// idle can still have moved its frame (`dropped_after_idle`), which
    /// reads fewer.
    pub probes: u64,
    /// Of the probes, those of a new grid's or a new path's startup queue
    /// (rule 4).
    pub startup_probes: u64,
    /// Changes of the floor (drops, rises and expiries).
    pub floor_changes: u64,
    /// Of those, rises by the floor-rise rule.
    pub floor_rises: u64,
    /// Floor rises read below the ceiling and sent to a check: one frame
    /// called at the ceiling first (rule 4).
    pub rise_checks: u64,
    /// Of those, checks whose frame landed as deep: the floor rose (counted
    /// in `floor_rises` too).
    pub rise_checks_deep: u64,
    /// Of those, checks whose frame landed at the floor: the floor stayed,
    /// and the lead the readings were called with is suspected until the
    /// next judged readings confirm or clear it (rule 4).
    pub rise_checks_kept: u64,
    /// Of those, suspected leads a judged frame below the ceiling confirmed
    /// by landing a refresh late again, read as the display's: the reserve
    /// took a proven miss ([`ReserveController::proven_miss`]). Each counts,
    /// one with no lead to step from (none was the learned one) included,
    /// so this can exceed the reserve's own count of proven misses.
    pub rise_checks_proven: u64,
    /// Of the rise checks, those whose check frame landed at the floor after
    /// an earlier check had already stayed there without the learned reserve
    /// stepping up: the floor rose (counted in `floor_rises` too).
    pub rise_checks_stalled: u64,
    /// Judged frames while a lead was suspected that landed one refresh past
    /// the floor yet read clean by the reserve's phase.
    pub suspects_read_clean: u64,
    /// Rises from floor 0 triggered by a sustained high share of late frames
    /// (counted in `floor_rises` too).
    pub floor_late_rises: u64,
    /// Of the rise checks, those dropped before a frame was called for them,
    /// at the start of one that came after idle or that left the check a
    /// second time (rule 4). Not those that went with a floor, plan, path or
    /// display change, or whose own frame gave no verdict.
    #[cfg(feature = "metrics")]
    pub rise_checks_dropped: u64,
    /// Readings above the floor.
    pub late_readings: u64,
    /// Plans given up because the gate or the wake came too late for them
    /// (a plan a path change moved back, taken as it was before the move,
    /// is not one: see `restores`).
    pub replans: u64,
    /// Plans a path change moved back, taken as they were before the move
    /// at a late wake (rule 1), in place of a replan.
    pub restores: u64,
    /// Frames started with their GPU unwarmed ([`Warmth::Unwarmed`]).
    pub unwarmed_starts: u64,
    /// Plans of unwarmed frames whose longer lead was past the wake: the
    /// frame was planned again for a later refresh (counted in `replans`
    /// too).
    pub unwarmed_replans: u64,
    /// Unwarmed frames read as GPU misses ([`Landing::GpuMiss`]): a present
    /// deadline's started on its warmed lead (`unwarmed_deadline_starts`),
    /// or one planned on an unwarmed prediction its G-time outran. Nonzero
    /// in steady use, it holds the pre-warm's default (F-841 ruling (c)).
    pub unwarmed_gpu_misses: u64,
    /// Unwarmed frames for a present deadline started on their warmed lead:
    /// the deadline keeps its target and lead, so the frame's GPU may end
    /// the late start past it (F-841 ruling (c)).
    pub unwarmed_deadline_starts: u64,
    /// Unwarmed frames started before [`crate::GPU_KNOWN_MIN`] unwarmed
    /// G-times were known on the display and path, planned at the warmed
    /// prediction plus [`UNWARMED_GPU_PRIOR`]: after each change of display
    /// or path, a stream's first ones (F-841 ruling (d)).
    pub unwarmed_prior_starts: u64,
    /// Times the pre-warm was switched off for its repeats (F-856, more than
    /// one in [`PREWARM_TRIP_SHARE`] of the frames planned with it on within
    /// [`PREWARM_TRIP_SPAN`]). Each re-arms on its own ([`Pacer::prewarm`]).
    pub prewarm_offs: u64,
    /// Of those, the ones within [`PREWARM_TRIP_SPAN`] of a re-arm: each
    /// doubled the wait before the next, up to [`PREWARM_MAX_GAP`].
    pub prewarm_failed_rearms: u64,
    /// Targets stepped over because a frame's drawable was held past its
    /// planned call (rule 7), less a skip already due that the move took
    /// (counted in `skipped_targets`).
    pub acquire_moves: u64,
    /// Frames whose drawable was held past their call but kept their plan,
    /// [`MOVES_IN_A_ROW`] frames before them having been moved.
    pub acquire_kept: u64,
    /// Frames whose acquire returned more than [`crate::PACED_CALL_SLACK`]
    /// after their planned call with no held drawable (a wait of
    /// [`HELD_DRAWABLE_WAIT`] or less): late from their own build, called
    /// late on their plan (rule 7).
    pub acquire_overruns: u64,
    /// Unread frames pushed out of the ring.
    pub given_up: u64,
    /// Skips and probes dropped because the frame they were due on came
    /// after idle, and probes dropped because the window's path changed
    /// while one was due (rule 4), their targets counted whole. A frame
    /// the skip itself moved past the after-idle edge counts here too, a
    /// plain frame (F-508) as a present deadline's (F-446): led there as
    /// after idle, its start cannot tell that move from a frame planned
    /// that far, so the refreshes the skip moved it by, repeated on the
    /// glass, are counted as dropped (see `probes`).
    pub dropped_after_idle: u64,
    /// Readings of frames presented after idle that the reserve did not
    /// read (rule 5).
    pub off_after_idle: u64,
    /// Readings below the path's lowest floor, on the first frame planned
    /// after a skip or probe, or on the frame after a lone frame held at the
    /// lowest (F-806), that the floor did not take at once (rule 4).
    pub shallow_held: u64,
    /// Of those, the ones the next readings did not confirm: the floor
    /// never took them.
    pub shallow_dropped: u64,
    /// Floors above the path's lowest that the ladder's probes found the
    /// path holding, made its lowest (rule 4).
    pub rebases: u64,
    /// Probes of a lowest floor the ladder set (rule 4); counted in
    /// `probes` too.
    pub rechecks: u64,
    /// Of `rechecks`, those armed on a full-screen path for a lowest no led
    /// frame had tested, at [`FULL_SCREEN_RECHECK_FIRST_GAP`] (F-1078).
    pub full_screen_rechecks: u64,
    /// Steady readings at the lowest on which a recheck due waited: G-hat
    /// left its frames no room to read the path (F-1078).
    pub recheck_gpu_waits: u64,
    /// Rechecks whose frame landed at the lowest with its GPU end too late
    /// to read the path: inconclusive, where it would have read the path
    /// unchanged (F-1078).
    pub recheck_gpu_blind: u64,
    /// Lowests a reading lowered that a reading against them refuted before
    /// [`LOWEST_CONFIRM_READINGS`] confirmed them: the lowest before came
    /// back (F-805, rule 4).
    pub lowest_restores: u64,
    /// Lowests a reading lowered that [`LOWEST_CONFIRM_READINGS`] steady
    /// readings confirmed (F-805, rule 4).
    pub lowest_confirms: u64,
    /// Frames led as a full-screen lowering to 0's keep-alive while it
    /// waits for its confirmation (rule 4, F-1078).
    pub keep_alives: u64,
    /// Of `keep_alives`, those that landed deeper than 0, whatever the
    /// floor their own reading left: they renew nothing and refute nothing.
    pub keep_alive_deep: u64,
}

/// The refresh grid learned from presented times: a fixed-rate display's
/// presented times sit on `anchor + k·T`.
///
/// Each presented time `p` after the newest one `q` is `k = round((p − q) /
/// T)` periods on; when `k` is 1 to [`GRID_MAX_GAP_PERIODS`] and `p − q` is
/// within T/5 of `k·T`, `(p − q) / k` is a sample. T is the median of the
/// newest [`GRID_SAMPLES`] samples, or the nominal period before the
/// first. The anchor is the newest presented time; before the first, the
/// first planned target holds it.
#[derive(Clone, Debug)]
pub struct PresentedGrid {
    presented_ns: Option<u64>,
    provisional_ns: Option<u64>,
    window: crate::sorted_window::SortedWindow<GRID_SAMPLES>,
    period_ns: u64,
}

impl PresentedGrid {
    /// A grid with no presented time yet, at `nominal_ns`.
    pub const fn new(nominal_ns: u64) -> Self {
        Self {
            presented_ns: None,
            provisional_ns: None,
            window: crate::sorted_window::SortedWindow::new(),
            period_ns: nominal_ns,
        }
    }

    /// A presented time, in presentation order; an older one is ignored.
    pub fn observe(&mut self, presented_ns: u64) {
        if let Some(last) = self.presented_ns {
            if presented_ns <= last {
                return;
            }
            let period = self.period_ns;
            let gap = presented_ns - last;
            if let Some(k) = (gap + period / 2).checked_div(period)
                && (1..=GRID_MAX_GAP_PERIODS).contains(&k)
                && gap.abs_diff(k * period) <= period / 5
            {
                // An unchanged window (the sample equals the one it evicts)
                // keeps the median, so the period is read only on a change.
                let changed = self.window.push((gap + k / 2) / k);
                if changed {
                    self.period_ns = self.window.nth(self.window.len() / 2);
                }
            }
        }
        self.presented_ns = Some(presented_ns);
    }

    /// The learned period (the nominal one before the first sample).
    pub const fn period_ns(&self) -> u64 {
        self.period_ns
    }

    /// The newest presented time.
    pub const fn anchor_ns(&self) -> Option<u64> {
        self.presented_ns
    }

    /// Whether the grid has a phase to round onto: a presented time, or
    /// before one the first frame's target.
    const fn anchored(&self) -> bool {
        self.presented_ns.is_some() || self.provisional_ns.is_some()
    }

    /// Samples the period stands on.
    pub const fn samples(&self) -> usize {
        self.window.len()
    }

    /// The first refresh at or after `need`; before the first presented
    /// time the first `need` asked anchors the grid.
    fn at_or_after(&mut self, need: u64) -> u64 {
        self.hold_provisional(need);
        self.target_for(need)
    }

    /// Before the first presented time, `at` anchors the grid, as the
    /// first [`Self::at_or_after`] anchors it.
    fn hold_provisional(&mut self, at: u64) {
        if self.presented_ns.or(self.provisional_ns).is_none() {
            self.provisional_ns = Some(at);
        }
    }

    /// [`Self::at_or_after`] with no write: `need` itself before any
    /// anchor, which the first `at_or_after` then takes.
    fn target_for(&self, need: u64) -> u64 {
        let Some(anchor) = self.presented_ns.or(self.provisional_ns) else {
            return need;
        };
        let period = i128::from(self.period_ns.max(1));
        let ahead = i128::from(need) - i128::from(anchor);
        let periods = ahead.div_euclid(period) + i128::from(ahead.rem_euclid(period) != 0);
        u64::try_from(i128::from(anchor) + periods * period).unwrap_or(need)
    }
}

/// A presented frame with no reading yet.
#[derive(Clone, Copy, Debug)]
struct Unread {
    id: u64,
    target_ns: u64,
    reserve_ns: i64,
    returned_ns: u64,
    /// Planned on a grid anchored at a presented time: its lateness means
    /// something.
    on_grid: bool,
    /// Planned after idle (rule 4).
    after_idle: bool,
    /// Its GPU-end plan ([`Lead`]).
    lead: Lead,
    /// Its submit's return, on the stamp clock.
    submitted_ns: u64,
    /// Its G-time, once [`Pacer::on_gpu_time`] gave it.
    gpu_ns: Option<u64>,
}

/// The newest started frame.
#[derive(Clone, Copy, Debug)]
struct Pending {
    target_ns: u64,
    glass_ns: u64,
    call_ns: u64,
    reserve_ns: i64,
    on_grid: bool,
    after_idle: bool,
    lead: Lead,
    called: bool,
}

/// What a frame's call lead was planned from, beyond the lead itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Lead {
    /// The GPU-end plan's E.
    margin_ns: Option<i64>,
    /// The G-time it was planned with.
    gpu_predicted_ns: Option<u64>,
    /// Held at a bound, cold, or before the phase (GPU-end plan), or
    /// planned on a key the pacer has since left.
    held: bool,
    /// Held at the call minimum on the key it was planned on
    /// ([`Scheduled::held_at_minimum`]); cleared when that key is left.
    held_at_minimum: bool,
    /// What the frame was called at the ceiling for, if anything: the
    /// pacer's measurement, which the reserve does not read.
    measure: Option<Measure>,
    /// Planned with the lead and floor of a path the window has since left
    /// ([`Pacer::set_path`]): no floor reads it, nor the reserve.
    left_path: bool,
    /// Started with its GPU unwarmed ([`Warmth::Unwarmed`]) on the GPU-end
    /// plan with no fixed lead: its G-time joins the unwarmed frames'.
    unwarmed: bool,
    /// It follows a target a planned repeat left empty (F-841): planned again
    /// for an unwarmed lead, or the frame right after one with a target empty
    /// before it, whatever left it (the repeat's longer lead or late call).
    /// Its reading below the path's lowest opens the shallow guard's run,
    /// [`REPEAT_GUARD_READINGS`] long (rule 4).
    unwarmed_gap: bool,
}

impl Lead {
    /// Whether it is the floor-rise check's frame.
    const fn is_check(&self) -> bool {
        matches!(self.measure, Some(Measure::Check))
    }

    /// Whether it is one of a recheck's frames.
    const fn is_recheck(&self) -> bool {
        matches!(self.measure, Some(Measure::Recheck))
    }

    /// Whether it is a lowering to 0's keep-alive.
    const fn is_keep_alive(&self) -> bool {
        matches!(self.measure, Some(Measure::KeepAlive))
    }
}

/// What a frame was led deep for ([`Lead::measure`]), at the ceiling or
/// short of it (a recheck at a full-screen lowest of 1, a keep-alive): the
/// pacer's measurement, which the reserve does not read, and whose landing
/// the pacer judges ([`Pacer::check_landing`]). One field, so a steady
/// frame's plan and reading test one byte for both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Measure {
    /// The floor-rise check's frame ([`RiseCheck`]).
    Check,
    /// One of a recheck's three frames, led deep (F-780 option (d),
    /// [`Pacer::recheck_led`]): the rise check's suspect does not read it
    /// either.
    Recheck,
    /// A full-screen lowering to 0's keep-alive, led deep while the lowering
    /// waits for its confirmation ([`Pacer::keep_alive_due`], F-1078): its
    /// landing at 0 renews the floor window; a deeper one renews nothing
    /// and refutes nothing. Neither the suspect nor the lowering's
    /// confirmation reads it.
    KeepAlive,
}

/// The next frame's plan.
#[derive(Clone, Copy, Debug)]
struct Plan {
    target_ns: u64,
    start_ns: u64,
    call_ns: u64,
    reserve_ns: i64,
    on_grid: bool,
    /// Past the after-idle edge ([`Pacer::idle_edge_ns`]): more than
    /// (drawables + floor) whole refreshes after the previous target, with
    /// an eighth of a refresh's tolerance, so no queue is in front of it
    /// (rule 4).
    after_idle: bool,
    lead: Lead,
    /// Planned again after a late wake: woken late again, it is planned
    /// from the wake and starts at once.
    replanned: bool,
    /// A rise check was due, and its call at the ceiling would have moved
    /// this frame past the after-idle edge, where the check is dropped: the
    /// frame keeps its own target and lead, and its start leaves the check
    /// for the next frame, once; a check already left is dropped
    /// ([`Pacer::take_due`], F-508 council Q1).
    leaves_check: bool,
    /// The refreshes a skip due moved it past its own target
    /// ([`Pacer::plain_moved`]): a path change that drops the skip (a
    /// probe's) moves it back, so it does not aim past refreshes for
    /// nothing (F-508 council F2, round 2).
    skip_moved: u8,
    /// The refreshes a path change moved it back by ([`Pacer::leave_path`]):
    /// woken past the moved-back start, the late wake takes the plan as it
    /// was before the move while that start is on time
    /// ([`Pacer::restored`]). A plan led at the ceiling for a check, deep
    /// for a recheck or after idle, or built afresh, has none; one led off
    /// the ceiling again keeps it (its target, start and call move
    /// together, so it is taken back at the lead it was given).
    moved_back: u8,
    /// Led at the G-time of unwarmed frames ([`Pacer::led_unwarmed`]):
    /// started warm or not, it keeps that lead.
    led_unwarmed: bool,
}

/// A floor rise waiting on its check (rule 4): the third judged reading at
/// a level above the floor came from a frame called below the ceiling, so
/// the next frame is called at the ceiling before the level is believed.
#[derive(Clone, Copy, Debug)]
struct RiseCheck {
    /// The level the readings read.
    level: i64,
    /// What steps up if the check lands at the floor: the third reading's
    /// call lead on a call-lead key, its E on the GPU-end plan; `None` when
    /// its lead was not the learned one (held at a bound or cold, or
    /// planned on another key).
    step_from_ns: Option<i64>,
    /// The floor the readings were read against: a check still pending
    /// when the floor moves is dropped.
    floor: i64,
    /// The check's frame is planned.
    planned: bool,
    /// A frame whose call at the ceiling would have crossed the after-idle
    /// edge left the check to the next frame ([`Plan::leaves_check`]): the
    /// next such frame drops it (F-508 council Q1).
    left: bool,
}

/// A lead suspected by a kept rise check (rule 4): the check's frame,
/// called at the ceiling, landed at the floor where three readings at the
/// lead had landed a refresh deeper. A display stall that ended in between
/// reads the same, so nothing steps until one of the next
/// [`SUSPECT_READINGS`] judged frames called below the ceiling lands late
/// again.
#[derive(Clone, Copy, Debug)]
struct Suspect {
    /// What steps up when it is confirmed ([`RiseCheck::step_from_ns`]).
    step_from_ns: Option<i64>,
    /// The judged readings left to confirm it.
    left: u8,
}

/// The judged readings below the ceiling that confirm a suspected lead by
/// landing late again; as many on time clear it (rule 4).
const SUSPECT_READINGS: u8 = 3;

/// The probe a skip due is (rule 4): what its frame does when it starts
/// ([`Pacer::spend_skip`]), and what dropping it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeKind {
    /// A startup probe: dropped at a path change, it tested the path left.
    Startup,
    /// The probe that confirms the floor the startup probes left: applied,
    /// it is done; dropped after idle, it is due again.
    Confirm,
    /// A probe of a floor above the path's lowest (the ladder): applied,
    /// it doubles the gap to the next and marks the floor probed; dropped
    /// after idle it marks it too (no queue stood in front of that frame).
    Ladder,
    /// A recheck of a lowest floor (one the ladder set, or one brought back
    /// over a lowering): applied, its frames' readings are its verdict
    /// ([`Recheck::Running`]); dropped after idle or at a path change, it
    /// tested nothing.
    Recheck,
}

/// Where the recheck of a lowest floor stands (rule 4): one the ladder set,
/// or one brought back over a lowering not confirmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Recheck {
    /// Due its wait ([`Recheck::gap_ns`]) after the first steady reading
    /// at the lowest once the confirmation has run ([`Pacer::recheck_at`]);
    /// `tries`: the rechecks before it since it was armed afresh (at most
    /// [`RECHECK_DOUBLINGS`]), each doubling the wait; `once`: one of them
    /// read the path unchanged, so this one, read so too, ends them;
    /// `fast`: armed on a full-screen path for a lowest no led frame has
    /// tested ([`Recheck::FULL_SCREEN`]), its first wait
    /// [`FULL_SCREEN_RECHECK_FIRST_GAP`].
    Armed { tries: u8, once: bool, fast: bool },
    /// Its skip is applied: the first frame judged after it gives the
    /// verdict, or its run below the lowest, held by the guard, does.
    /// `tries`, `once` and `fast` as it was armed with.
    Running { tries: u8, once: bool, fast: bool },
    /// Two rechecks read the path unchanged with no re-arm between (an
    /// inconclusive one between keeps the first): no more until something
    /// re-arms it (a reading lower than the lowest, a lowest the ladder
    /// sets again, a lowest brought back over a lowering for one more, a
    /// new grid or pacer).
    Done,
}

impl Recheck {
    /// Armed afresh, its wait [`RECHECK_FIRST_GAP`]: a lowest the ladder
    /// set, or a lowest a reading lowered (a re-arm).
    const ARMED: Self = Self::Armed {
        tries: 0,
        once: false,
        fast: false,
    };

    /// Armed for one recheck, its wait [`RECHECK_FIRST_GAP`]: read
    /// unchanged, it is done ([`Recheck::brought_back`]).
    const ONCE: Self = Self::Armed {
        tries: 0,
        once: true,
        fast: false,
    };

    /// Armed afresh on a full-screen path for a lowest above 0 that no led
    /// frame has tested (F-1078): one the startup probes left, one a
    /// reading lowered, or one the path takes back on its return. Its wait
    /// is [`FULL_SCREEN_RECHECK_FIRST_GAP`], doubled by each recheck up to
    /// [`RECHECK_MAX_GAP`].
    const FULL_SCREEN: Self = Self::Armed {
        tries: 0,
        once: false,
        fast: true,
    };

    /// The rechecks before this one since it was armed afresh.
    const fn tries(self) -> u8 {
        match self {
            Self::Armed { tries, .. } | Self::Running { tries, .. } => tries,
            Self::Done => 0,
        }
    }

    /// Whether it was armed with [`FULL_SCREEN_RECHECK_FIRST_GAP`].
    const fn fast(self) -> bool {
        match self {
            Self::Armed { fast, .. } | Self::Running { fast, .. } => fast,
            Self::Done => false,
        }
    }

    /// Where it stands once the frames it was reading are gone (a path
    /// change, a lowest brought back): one running is armed again, as it
    /// was; one armed or done stays.
    const fn paused(self) -> Self {
        match self {
            Self::Running { tries, once, fast } => Self::Armed { tries, once, fast },
            stood => stood,
        }
    }

    /// The recheck of a lowest brought back over a lowering not confirmed
    /// (F-805, rule 4), by a rise or a lone refuter ([`Pacer::restore_lowest`])
    /// or kept for its path at a path change (F-829), from where it
    /// `stood`: one running is armed again,
    /// as it was ([`Recheck::paused`]); one armed stays; one done, or none
    /// (a lowest the ladder did not set), is armed for one
    /// ([`Recheck::ONCE`]). The lowering was a reading lower than that
    /// lowest, which re-arms a recheck done; and a path that did come back
    /// shallower keeps its frames queued a refresh deep at the floor
    /// brought back, which only a recheck drains. Brought back, it waits
    /// as one the ladder set ([`RECHECK_FIRST_GAP`] doubled, F-1078): a
    /// lowering refuted is the shallow landing's cue, where every recheck
    /// is a chance of another. A full-screen one keeps its wait, at least
    /// [`RECHECK_FIRST_GAP`]: its count of doublings from
    /// [`FULL_SCREEN_RECHECK_FIRST_GAP`] is taken back by the doublings
    /// between the two first waits.
    const fn brought_back(stood: Option<Self>) -> Self {
        match stood {
            Some(Self::Armed { tries, once, fast } | Self::Running { tries, once, fast }) => {
                Self::Armed {
                    tries: if fast {
                        tries.saturating_sub(FAST_TO_SLOW_DOUBLINGS)
                    } else {
                        tries
                    },
                    once,
                    fast: false,
                }
            }
            Some(Self::Done) | None => Self::ONCE,
        }
    }

    /// The recheck of a lowest brought back or settled by the ladder after a
    /// lowering failed to hold: a running recheck failed its attempt and
    /// doubles its wait (stepping before converting a full-screen fast wait to
    /// the plain schedule, so `1 s -> 4 s -> 8 s -> ... -> 64 s`); an armed
    /// recheck keeps its wait on the plain schedule; one done or none arms for
    /// one ([`Recheck::ONCE`]).
    const fn after_failed_lowering(stood: Option<Self>) -> Self {
        match stood {
            Some(Self::Running { tries, once, fast }) => {
                let next = if fast {
                    tries
                        .saturating_add(1)
                        .saturating_sub(FAST_TO_SLOW_DOUBLINGS)
                } else {
                    tries.saturating_add(1)
                };
                Self::Armed {
                    tries: if next < RECHECK_DOUBLINGS {
                        next
                    } else {
                        RECHECK_DOUBLINGS
                    },
                    once,
                    fast: false,
                }
            }
            stood => Self::brought_back(stood),
        }
    }

    /// Whether one recheck before this one read the path unchanged.
    const fn once(self) -> bool {
        match self {
            Self::Armed { once, .. } | Self::Running { once, .. } => once,
            Self::Done => false,
        }
    }

    /// The wait before an armed recheck with `tries` rechecks before it
    /// since it was armed afresh: [`RECHECK_FIRST_GAP`], or
    /// [`FULL_SCREEN_RECHECK_FIRST_GAP`] if `fast`, doubled that often, at
    /// most [`RECHECK_MAX_GAP`] (the shift capped here as well as where
    /// `tries` is counted).
    fn gap_ns(tries: u8, fast: bool) -> u64 {
        if fast {
            FULL_SCREEN_RECHECK_FIRST_GAP_NS << tries.min(FULL_SCREEN_RECHECK_DOUBLINGS)
        } else {
            RECHECK_FIRST_GAP_NS << tries.min(RECHECK_DOUBLINGS)
        }
    }

    /// The most doublings of the first wait: its `tries` stop there.
    const fn doublings(fast: bool) -> u8 {
        if fast {
            FULL_SCREEN_RECHECK_DOUBLINGS
        } else {
            RECHECK_DOUBLINGS
        }
    }
}

/// Sustained high late-frame share while the floor stands at 0: 1-second
/// buckets on the presented clock, created only once a late reading arrives
/// at floor 0 and cleared on any clean/sparse second or floor change.
#[derive(Clone, Copy, Debug)]
struct Floor0Late {
    start_ns: NonZeroU64,
    last_e: i64,
    total: u16,
    late: u16,
    bad_secs: u8,
    no_e_secs: u8,
}

/// Recent readings' lateness, for the floor: a fixed ring of the last
/// [`FLOOR_SLOTS`] puts, and over it a monotone queue of the ring slots that
/// can still be the floor (F-340). The queue holds, oldest first, readings
/// whose lateness rises strictly: a reading with a newer one at or below it
/// can never be the floor again, since the newer one leaves the span and the
/// ring no sooner. Its front is then the floor, read in O(1) where the ring
/// was scanned whole three or four times a reading.
///
/// That holds while the ring's times never go back. A put earlier than the
/// newest (no display reading does it; a test can) is kept exact by reading
/// the floor from the ring, as before, until that put's predecessor has left
/// the ring; the queue is then rebuilt from it.
///
/// The floor only changes with a push or a clear, so each push reads it
/// once and keeps it: the five or so reads between two readings (the
/// plan's after-idle edge, the start's glass, the reading's own judgement)
/// are a load each (F-449), and the ring is scanned once a push, not once a
/// read.
#[derive(Clone, Debug)]
struct FloorWindow {
    at: [u64; FLOOR_SLOTS],
    late: [i8; FLOOR_SLOTS],
    len: usize,
    next: usize,
    /// The queue's ring slots, a ring itself from `head`, `held` long.
    queue: [u8; FLOOR_SLOTS],
    head: usize,
    held: usize,
    /// Puts left before the ring's times run forward again; while above 0,
    /// the floor is read from the ring.
    scan_puts: usize,
    /// The floor as of the newest push ([`Self::read`]); `None` while the
    /// window is empty.
    floor: Option<i8>,
}

const _: () = assert!(
    FLOOR_SLOTS <= 1 << u8::BITS,
    "a queue entry is a ring slot in a u8"
);

impl FloorWindow {
    const fn new() -> Self {
        Self {
            at: [0; FLOOR_SLOTS],
            late: [0; FLOOR_SLOTS],
            len: 0,
            next: 0,
            queue: [0; FLOOR_SLOTS],
            head: 0,
            held: 0,
            scan_puts: 0,
            floor: None,
        }
    }

    const fn clear(&mut self) {
        self.len = 0;
        self.next = 0;
        self.head = 0;
        self.held = 0;
        self.scan_puts = 0;
        self.floor = None;
    }

    /// A reading `late` at `at`. A reading more than [`FLOOR_SPAN`] after
    /// the newest ages out every one before it and would be the floor
    /// alone; the floor they gave is kept, as read at `at`, so it outlives
    /// the rest. A kept floor is kept again by the next such reading: while
    /// readings stay that far apart, the floor is the lowest since the last
    /// burst (rule 4).
    fn push(&mut self, at: u64, late: i64) {
        if self.len > 0 && self.newest().saturating_add(FLOOR_SPAN_NS) < at {
            return self.rest(at, late);
        }
        self.put(at, late);
        self.floor = self.read();
    }

    /// A reading `late` at `at` after a rest: the floor is kept, as read at
    /// `at`. [`Self::push`] takes it for a gap of more than [`FLOOR_SPAN`];
    /// a lone frame's reading, whatever its gap (F-775).
    #[cold]
    #[inline(never)]
    fn rest(&mut self, at: u64, late: i64) {
        if let Some(floor) = self.floor() {
            self.put(at, floor);
        }
        self.put(at, late);
        self.floor = self.read();
    }

    fn put(&mut self, at: u64, late: i64) {
        let back_in_time = self.len > 0 && at < self.newest();
        let slot = self.next;
        // The slot about to be overwritten is the ring's oldest; in the
        // queue it can only be the front.
        if self.len == FLOOR_SLOTS && self.held > 0 && usize::from(self.queue[self.head]) == slot {
            self.pop_front();
        }
        self.at[slot] = at;
        self.late[slot] = late.clamp(i64::from(i8::MIN), i64::from(i8::MAX)) as i8;
        self.next = (self.next + 1) % FLOOR_SLOTS;
        self.len = (self.len + 1).min(FLOOR_SLOTS);
        if back_in_time {
            // Its predecessor leaves the ring within FLOOR_SLOTS puts.
            self.scan_puts = FLOOR_SLOTS;
            return;
        }
        if self.scan_puts > 0 {
            self.scan_puts -= 1;
            if self.scan_puts == 0 {
                self.rebuild();
            }
            return;
        }
        self.enqueue(slot);
    }

    /// Add the newest put's `slot` at the back, then drop the front readings
    /// it ages out of the span.
    fn enqueue(&mut self, slot: usize) {
        let late = self.late[slot];
        while self.held > 0 && self.late[self.back()] >= late {
            self.held -= 1;
        }
        self.queue[(self.head + self.held) % FLOOR_SLOTS] = slot as u8;
        self.held += 1;
        let newest = self.at[slot];
        while self.at[usize::from(self.queue[self.head])].saturating_add(FLOOR_SPAN_NS) < newest {
            self.pop_front();
        }
    }

    /// The queue anew from the ring, oldest first (the ring's times run
    /// forward again).
    fn rebuild(&mut self) {
        self.head = 0;
        self.held = 0;
        for i in 0..self.len {
            self.enqueue((self.next + FLOOR_SLOTS - self.len + i) % FLOOR_SLOTS);
        }
    }

    const fn back(&self) -> usize {
        self.queue[(self.head + self.held - 1) % FLOOR_SLOTS] as usize
    }

    const fn pop_front(&mut self) {
        self.head = (self.head + 1) % FLOOR_SLOTS;
        self.held -= 1;
    }

    /// The newest reading's time; meaningless while the window is empty.
    const fn newest(&self) -> u64 {
        self.at[(self.next + FLOOR_SLOTS - 1) % FLOOR_SLOTS]
    }

    /// The newest time of a reading at `level` or shallower among those
    /// the ring holds, or `None`. A scan of the ring: only a lowering's
    /// keep-alive asks ([`Pacer::keep_alive_due`]).
    fn newest_at_most(&self, level: i64) -> Option<u64> {
        (0..self.len)
            .map(|back| (self.next + FLOOR_SLOTS - 1 - back) % FLOOR_SLOTS)
            .filter(|&slot| i64::from(self.late[slot]) <= level)
            .map(|slot| self.at[slot])
            .max()
    }

    /// The lowest lateness within [`FLOOR_SPAN`] of the newest reading, as
    /// the newest push read it.
    const fn floor(&self) -> Option<i64> {
        match self.floor {
            Some(floor) => Some(floor as i64),
            None => None,
        }
    }

    /// The floor, read from the window: the queue's front, or the ring
    /// while `scan_puts` is above 0.
    fn read(&self) -> Option<i8> {
        if self.len == 0 {
            return None;
        }
        if self.scan_puts == 0 {
            return Some(self.late[usize::from(self.queue[self.head])]);
        }
        let newest = self.newest();
        let mut lowest = i8::MAX;
        // The filled slots are 0..len, wrapped or not.
        for slot in 0..self.len {
            if self.at[slot].saturating_add(FLOOR_SPAN_NS) >= newest {
                lowest = lowest.min(self.late[slot]);
            }
        }
        Some(lowest)
    }
}

/// The pacer's glass clock (F-449): where each started frame is expected on
/// the glass ([`PaceStart::glass_ns`]), from the newest started frame's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GlassClock {
    /// The newest started frame's glass less its target, before the `max`
    /// that keeps the glass from going back.
    offset_ns: u64,
    /// The newest started frame's target; `None` before the first.
    target_ns: Option<u64>,
    /// The newest started frame's glass; 0 before the first.
    glass_ns: u64,
}

impl GlassClock {
    const fn new() -> Self {
        Self {
            offset_ns: 0,
            target_ns: None,
            glass_ns: 0,
        }
    }

    /// The clock once a frame aimed at `target_ns` starts, `after_idle` or
    /// not, on a grid of `period_ns` whose floor is `floor`. The offset
    /// moves toward `floor · T` by at most ⌈advance / [`GLASS_SLEW_DIV`]⌉,
    /// the advance being the target's over the newest started frame's (0
    /// where it goes back); it takes `floor · T` at once on the first frame
    /// and after idle, and holds where no floor is read. The glass is the
    /// target plus the offset, and never before the newest started frame's.
    /// Pure: a start commits it.
    fn solve(&self, target_ns: u64, after_idle: bool, floor: Option<i64>, period_ns: u64) -> Self {
        let wanted = self.wanted(floor, period_ns);
        let offset_ns = match self.target_ns {
            // An offset at the one wanted stays (the steady frames).
            Some(last) if !after_idle && self.offset_ns != wanted => {
                let step = target_ns.saturating_sub(last).div_ceil(GLASS_SLEW_DIV);
                if wanted >= self.offset_ns {
                    self.offset_ns.saturating_add(step).min(wanted)
                } else {
                    self.offset_ns.saturating_sub(step).max(wanted)
                }
            }
            _ => wanted,
        };
        Self {
            offset_ns,
            target_ns: Some(target_ns),
            glass_ns: target_ns.saturating_add(offset_ns).max(self.glass_ns),
        }
    }

    /// The offset the clock moves toward: `floor · T`, or where no floor
    /// is read, the offset it holds.
    fn wanted(&self, floor: Option<i64>, period_ns: u64) -> u64 {
        floor.map_or(self.offset_ns, |floor| {
            floor.max(0).unsigned_abs().saturating_mul(period_ns)
        })
    }

    /// The newest started frame moved `by` later (rule 7): its glass is
    /// solved again from its moved target at the same offset (never before
    /// the glass it had), and the target the next frame's advance counts
    /// from moves with it, so the move itself is no advance to slew by.
    /// Unclamped, the glass moves `by`: the move is taken to cost the glass
    /// that much, as a miss's does. A move that drains a refresh of queue
    /// the floor counted costs it nothing; the frames after it are stamped
    /// a refresh early until the floor's fall is read and slewed (rule 8).
    fn moved(&mut self, by: u64) {
        if let Some(target) = self.target_ns.as_mut() {
            *target = target.saturating_add(by);
            self.glass_ns = target.saturating_add(self.offset_ns).max(self.glass_ns);
        }
    }
}

/// Whether a target `target_ns` comes after idle, `edge` being the
/// after-idle edge after the previous target (`None` before one: no
/// target does).
fn past_edge(edge: Option<u64>, target_ns: u64) -> bool {
    edge.is_some_and(|edge| target_ns > edge)
}

/// `at` moved by a signed `by`, saturating.
fn add_signed(at: u64, by: i64) -> u64 {
    at.saturating_add_signed(by)
}

/// The pre-warm's gate (F-856, [`Pacer::prewarm`]): the repeats it cost,
/// and when it comes back. Written only on a counted repeat
/// ([`Pacer::prewarm_repeat`]) and by the host's switch
/// ([`Pacer::set_prewarm`]).
#[derive(Clone, Copy, Debug, Default)]
struct PrewarmGate {
    /// The newest counted repeats. The slot `next` names the oldest once
    /// `held` is full.
    repeats: [PrewarmMark; PREWARM_RING],
    next: u8,
    /// Repeats counted since the host's switch came on, up to the ring's.
    held: u8,
    /// Where the counting started, the host's switch on (or its first on
    /// while on, a trip's wait not running): the frames before the oldest
    /// repeat held are counted from it. `None`: from the window's first
    /// frame.
    since: Option<PrewarmMark>,
    /// The frames planned while a trip held the pre-warm off, so far: the
    /// frames are counted on, not by their ids alone (manager ruling
    /// 2026-12-13 (A)). Each wait's are read at the first repeat after it,
    /// or at the host's first on while on after it ([`Self::on_frame`]).
    off_frames: u64,
    /// The instant and the frame id (not less `off_frames`) a trip's wait
    /// started from, until its frames are read. The host's on from off
    /// moves it to the on while the wait runs, and drops it after: the
    /// frames before the on are before the count.
    off_from: Option<(u64, u64)>,
    /// The repeats counted, all told (tests read each trip's).
    #[cfg(test)]
    counted: u64,
    /// The doublings of [`PREWARM_FIRST_GAP`] the newest trip waited.
    doublings: u8,
    /// When the pre-warm comes back after the newest trip: the re-arm.
    rearm_ns: Option<u64>,
}

/// A point the gate counts from (F-856): a counted repeat, or the host's
/// switch on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PrewarmMark {
    at_ns: u64,
    /// The newest frame id called then, less the frames a trip held the
    /// pre-warm off for before it ([`PrewarmGate::off_frames`]).
    frame: u64,
    /// How long a trip's wait held the pre-warm off from here: the trip
    /// this repeat made, or the wait still running at the host's on. 0 for
    /// none.
    wait_ns: u64,
}

impl PrewarmGate {
    /// The held repeat `back` from the newest (0).
    fn nth(&self, back: usize) -> PrewarmMark {
        self.repeats[(usize::from(self.next) + PREWARM_RING - 1 - back) % PREWARM_RING]
    }

    /// The newest held repeat, to write.
    fn newest(&mut self) -> &mut PrewarmMark {
        &mut self.repeats[(usize::from(self.next) + PREWARM_RING - 1) % PREWARM_RING]
    }

    /// The frames planned on up to `frame`, a frame id called at `at_ns`:
    /// a trip's wait before it, not yet read, is read here, its frames as
    /// their instants fall between its start and `at_ns`, spread evenly (no
    /// id is read at the re-arm, which writes nothing). A window idle for a
    /// while after the re-arm is counted frames planned in the wait as on,
    /// and one idle in the wait the reverse: bounded by the share's count
    /// above and the floor below. A window planning through it, exact.
    fn on_frame(&mut self, at_ns: u64, frame: u64) -> u64 {
        if let Some((off_ns, off_frame)) = self.off_from.take() {
            let wait = self
                .rearm_ns
                .map_or(0, |rearm| rearm.saturating_sub(off_ns));
            let span = at_ns.saturating_sub(off_ns);
            let frames = frame.saturating_sub(off_frame);
            self.off_frames = self.off_frames.saturating_add(if span == 0 {
                frames
            } else {
                (u128::from(frames) * u128::from(wait.min(span)) / u128::from(span)) as u64
            });
        }
        frame.saturating_sub(self.off_frames)
    }

    /// Whether the repeats held, the newest at `at_ns` with `frame` planned
    /// on then ([`Self::on_frame`]), trip the gate: [`PREWARM_TRIP_REPEATS`]
    /// or more within [`PREWARM_TRIP_SPAN`] of it, and those before it more
    /// than one in [`PREWARM_TRIP_SHARE`] of the frames planned on in the
    /// span (the span ends on this one: counted too, a steady stream at the
    /// bar would trip). The frames: those planned on from the span's start,
    /// read between the repeat before the span (or the host's switch on)
    /// and the oldest within it, as their instants fall, the wait after
    /// the one before cut out (no frame is planned on there); with neither
    /// before the span, from the switch on, or from the window's first
    /// frame. They are read as spread evenly over the instants: a window
    /// that idled there and then ran is counted more frames in the span, up
    /// to what one at its full rate plans; one that ran and then idled,
    /// fewer, down to the floor's. A ring full within the span trips.
    fn over_share(&self, at_ns: u64, frame: u64) -> bool {
        let start = at_ns.saturating_sub(PREWARM_TRIP_SPAN_NS);
        let held = usize::from(self.held);
        let in_span = (0..held)
            .take_while(|&back| self.nth(back).at_ns >= start)
            .count();
        if in_span < PREWARM_TRIP_REPEATS {
            return false;
        }
        if in_span == PREWARM_RING {
            return true;
        }
        let oldest = self.nth(in_span - 1);
        let before = if in_span < held {
            Some(self.nth(in_span))
        } else {
            self.since
        };
        let from = match before {
            Some(before) if before.at_ns < start => {
                let on = (oldest.at_ns - before.at_ns).saturating_sub(before.wait_ns);
                let into = (start - before.at_ns).saturating_sub(before.wait_ns);
                let frames = u128::from(oldest.frame.saturating_sub(before.frame));
                let read = if on == 0 {
                    0
                } else {
                    (frames * u128::from(into) / u128::from(on)) as u64
                };
                before.frame.saturating_add(read)
            }
            Some(before) => before.frame,
            None => 0,
        };
        (in_span as u64 - 1) * PREWARM_TRIP_SHARE > frame.saturating_sub(from)
    }
}

/// One window's pacer. See the module docs.
#[derive(Clone, Debug)]
pub struct Pacer {
    display: Option<PaceDisplay>,
    grid: PresentedGrid,
    unread: [Option<Unread>; UNREAD_SLOTS],
    /// The oldest slot: the next frame goes there.
    unread_next: usize,
    pending: Option<Pending>,
    plan: Option<Plan>,
    last_target_ns: Option<u64>,
    /// The glass clock (F-449, [`PaceStart::glass_ns`]): the newest started
    /// frame's offset of its glass after its target, that target, and that
    /// glass. [`Pacer::follow`] keeps the target and the glass and seeds the
    /// offset for the new grid ([`Pacer::seed_glass`]).
    glass: GlassClock,
    /// Targets to skip, due until a frame's start takes them
    /// ([`Pacer::take_due`]), a frame moved on its acquire spends them
    /// ([`Pacer::on_acquired`], rule 7), or a path change drops a probe's
    /// ([`Pacer::set_path`]); a plan is aimed past them meanwhile, counted
    /// from the next target after the newest started frame's.
    skip_due: u64,
    /// After a skip, readings are judged again from the frame with this
    /// target (the first planned after it) on.
    judge_from: Option<u64>,
    /// The newest frame its acquire moved (rule 7), or planned again for an
    /// unwarmed lead (F-841): its target and the targets it stepped over or
    /// left empty. A reading above the floor of a frame planned before it
    /// skips only past those, which the move drained. A newer move replaces
    /// it: a second miss's move drains that miss's own queue, so an older
    /// reading still asks for the rest of its own. A repeat adds to it (no
    /// reading of a repeat's own asks for its targets), and so does the
    /// repeated frame's own move (F-858).
    moved: Option<(u64, u64)>,
    /// The part of `moved`'s count an older move or repeat drained, with
    /// that one's target (F-858): its targets lie before that target, so a
    /// reading at or past it takes them off `moved`'s count. Set only while
    /// `moved` is.
    moved_waiting: Option<(u64, u64)>,
    /// The frames moved on their acquire since a drawable last came in
    /// time.
    moves_in_row: u32,
    window: FloorWindow,
    /// Judged readings in a row at one level above the floor: the level
    /// and how many.
    rise: Option<(i64, u32)>,
    rise_readings: u32,
    /// A shallower landing waiting for its confirmation (rule 4): the
    /// highest level of its run of readings below the path's lowest floor,
    /// and how many more readings below it lower the floor. A guard's run
    /// needs [`FLOOR_DROP_READINGS`] in all, its first held; one a lone
    /// frame opened (F-806) [`LONE_GUARD_READINGS`], the lone frame's the
    /// first, which went to the floor window at the lowest, held by nothing.
    /// A run a frame after a planned repeat's gap opened (F-841,
    /// [`Lead::unwarmed_gap`]) needs [`REPEAT_GUARD_READINGS`], its first
    /// held.
    shallow: Option<(i64, u32)>,
    /// The run in `shallow` is one a lone frame opened that held no reading
    /// yet (F-806). Set by each run's opening, read only while one is open.
    shallow_untouched: bool,
    /// The lowest floor read on the window's path since that path's
    /// startup probes; `None` until they end.
    base: Option<i64>,
    /// Lone frames in a row whose readings landed below `base` (F-781): the
    /// highest level they read, how many (saturating), and the presented
    /// time of the first; [`LONE_DROP_READINGS`] or more over
    /// [`LONE_DROP_SPAN`] lower the floor to that level (rule 4), as a guard
    /// run does.
    lone_below: Option<(i64, u8, u64)>,
    /// While a lowest a reading lowered is not yet confirmed (F-805, rule
    /// 4): the lowest before it, its recheck as it stood, and the steady
    /// readings in a row at the new one so far
    /// ([`LOWEST_CONFIRM_READINGS`] confirm it).
    lowered_from: Option<(i64, Option<Recheck>, u32)>,
    /// While a full-screen lowering to 0 waits for its confirmation, armed
    /// by the lowering: E at the lowering, then at the last keep-alive
    /// ([`Self::keep_alive_due`], F-1078). Disarmed when the lowering is
    /// confirmed, restored or settled, and by a path, plan or display
    /// change.
    keep_alive_e: Option<i64>,
    /// The lowest floor of each path the window left on this grid, kept
    /// once that path's startup probes and their confirmation had run: the
    /// path's `base` when the window comes back to it, and, when the ladder
    /// set it, where its recheck stood (a path change re-arms nothing: one
    /// done stays done; one running, its verdict lost with the path's
    /// frames, is armed), bar a lowest kept over a lowering not yet
    /// confirmed, whose recheck is brought back ([`Recheck::brought_back`],
    /// F-829). Slots taken in turn.
    path_bases: [Option<(PacePath, i8, Option<Recheck>)>; PATH_BASES],
    path_bases_next: u8,
    /// The path changed: the first reading of a frame planned on the new
    /// one clears the floor window (the old path's readings) before it
    /// reads. Till then the floor plans as the old path's, as the frames in
    /// front were planned.
    floor_left: bool,
    /// The lowest level a startup probe was taken at, and whether the
    /// latest changed nothing; `None` on a new grid, and on a path with no
    /// lowest floor kept.
    startup: Option<(i64, bool)>,
    /// The presented time from which a probe of a floor above `base` is
    /// due.
    probe_at: Option<u64>,
    probe_gap_ns: u64,
    /// When an armed recheck of the lowest floor is due (rule 4): `None`
    /// until the first steady reading at the lowest once the confirmation
    /// has run, then that reading's time plus the recheck's wait
    /// ([`Recheck::gap_ns`]).
    recheck_at: Option<u64>,
    /// Where the recheck of the path's lowest floor stands (rule 4): `None`
    /// when the ladder did not set that lowest and no lowering over it was
    /// refuted or cut off by a path change. Armed when it does (for one recheck
    /// when such a lowering is: [`Recheck::brought_back`]), the recheck runs;
    /// read unchanged twice with no re-arm between it is done, and the rechecks
    /// stop until a reading lowers that lowest, the ladder sets one again, or a
    /// display, mode or rate change starts the grid again (as a new pacer
    /// does). A path change keeps it with the path left.
    recheck: Option<Recheck>,
    /// The frames after an applied recheck's own still to be led deep
    /// (F-780 option (d)): 2 as its skip is applied, one fewer as each
    /// starts; 0 once its verdict is in or it is dropped (a frame after
    /// idle, a path, plan, floor or display change).
    recheck_frames: u8,
    /// The presented time from which one more probe confirms the floor the
    /// startup probes left (rule 4); `None` before they end and once it is
    /// applied.
    confirm_at: Option<u64>,
    /// The skip due is a probe, of this kind: its frame's start spends it
    /// ([`Self::spend_skip`]), a path change drops it. `None` with no skip
    /// due, or one a late reading asked for.
    probe_due: Option<ProbeKind>,
    /// A floor rise waiting on its check at the ceiling (rule 4).
    check: Option<RiseCheck>,
    /// A lead a kept check suspects, waiting for its confirmation (rule 4).
    suspect: Option<Suspect>,
    /// After a rise check stayed at its floor: the learned reserve E (or m)
    /// when it stayed, and the count of consecutive steady clean frames since.
    /// A second rise check staying without the reserve stepping up believes
    /// the rise; [`SUSPECT_READINGS`] steady clean frames clear it.
    kept_check: Option<(i64, u8)>,
    /// Sustained high late-frame share while the floor stands at 0 (`None` on
    /// steady clean streams).
    floor0_late: Option<Floor0Late>,
    /// A probe's frame started since the floor last moved: while the floor
    /// stands above `base`, the reserve steps down again only then (rule 4).
    floor_probed: bool,
    /// Boxed, as is `gpu`: the two hold about 5 KB that an unpaced loop
    /// never reads, kept out of the window loop's own struct so that its
    /// other fields stay near its start (measured on the timing check when
    /// they held 2.7 KB: host/idle_tick +1.18 % with them inline, +0.53 %
    /// boxed). One allocation each, in [`Pacer::new`].
    reserve: Box<ReserveController>,
    /// How the call lead is planned (rule 5).
    plan_kind: PacePlan,
    /// The window's presentation path: the GPU-end plan's key names it.
    path: PacePath,
    /// The newest G-times on this display and path, and the prediction for
    /// the next frame they give, kept as each arrives.
    gpu: Box<GpuTimes>,
    gpu_predicted: Option<GpuPrediction>,
    /// The newest unwarmed frames' ([`Warmth::Unwarmed`]) G-times on this
    /// display and path, each as its excess over the warmed prediction
    /// when it came, kept apart from `gpu`, and their prediction.
    gpu_unwarmed: Box<GpuTimes>,
    gpu_unwarmed_predicted: Option<GpuPrediction>,
    /// Unwarmed G-times since the newest warmed one: from
    /// [`GPU_TIMES`] on, they join `gpu` too.
    unwarmed_run: u32,
    /// Which called frames were unwarmed, bit `id % 64`, set at the present
    /// call and spent by the G-time: their G-times may come after their
    /// readings.
    unwarmed_ids: u64,
    /// The newest started frame was unwarmed, or planned again for one: the
    /// next is led for one while its start allows
    /// ([`Pacer::led_after_unwarmed`]).
    after_unwarmed: bool,
    /// The newest started frame was planned again for an unwarmed lead: the
    /// next, if it leaves a target empty, is marked ([`Lead::unwarmed_gap`]).
    /// Written only where it is read ([`Pacer::unwarmed_gap`]).
    after_repeat: bool,
    /// From when the host pre-warms ([`Pacer::prewarm`], F-856): 0 from the
    /// start, the re-arm while a trip holds it off, `u64::MAX` while the
    /// host's switch is off ([`Pacer::set_prewarm`]).
    prewarm_from_ns: u64,
    /// The newest frame id a present call gave ([`Pacer::on_present_called`]).
    last_called_id: Option<u64>,
    /// The first frame id whose G-time joins [`Self::gpu`]: frames called
    /// before the G-times were last cleared ran on another display or path.
    gpu_from_id: u64,
    /// The one-sided plan's baseline g_ref, the median of the first
    /// [`GPU_REF_FRAMES`] predictions since the G-times were last cleared;
    /// `None` until then.
    gpu_ref: Option<u64>,
    /// Those predictions, `gpu_ref_len` of them so far. Boxed, as `gpu` is
    /// (2 KB an unpaced loop never reads); one allocation, in
    /// [`Pacer::new`].
    gpu_ref_from: Box<[u64; GPU_REF_FRAMES as usize]>,
    gpu_ref_len: usize,
    /// A measurement arm, not the product: the plan's learned quantity held
    /// at this value (m on the call-lead plans, E on the GPU-end plan).
    fixed_lead_ns: Option<i64>,
    /// A measurement arm, not the product: the GPU-end judge's rank held at
    /// this value on every display ([`Pacer::set_judge_rank`]); `None`, the
    /// product, takes each display's ([`PaceDisplay::judge_rank`]).
    judge_rank_arm: Option<u8>,
    counts: PaceCounts,
    /// The repeats the gate counts ([`Pacer::prewarm_repeat`]): written
    /// only on the pre-warm's cold paths, so kept off the per-frame fields.
    prewarm_gate: PrewarmGate,
    /// The gate never trips: a test of the told plan itself, the host
    /// arming every frame whatever the gate says.
    #[cfg(test)]
    prewarm_gate_open: bool,
}

impl Default for Pacer {
    fn default() -> Self {
        Self::new()
    }
}

impl Pacer {
    /// No display yet. Allocates the reserve, the G-time ring and the
    /// one-sided plan's first predictions, once.
    pub fn new() -> Self {
        Self {
            display: None,
            grid: PresentedGrid::new(0),
            unread: [None; UNREAD_SLOTS],
            unread_next: 0,
            pending: None,
            plan: None,
            last_target_ns: None,
            glass: GlassClock::new(),
            skip_due: 0,
            judge_from: None,
            moved: None,
            moved_waiting: None,
            moves_in_row: 0,
            window: FloorWindow::new(),
            rise: None,
            rise_readings: FLOOR_RISE_READINGS,
            shallow: None,
            shallow_untouched: false,
            base: None,
            lone_below: None,
            lowered_from: None,
            keep_alive_e: None,
            path_bases: [None; PATH_BASES],
            path_bases_next: 0,
            floor_left: false,
            startup: None,
            probe_at: None,
            probe_gap_ns: PROBE_FIRST_GAP_NS,
            recheck_at: None,
            recheck: None,
            recheck_frames: 0,
            confirm_at: None,
            probe_due: None,
            check: None,
            suspect: None,
            kept_check: None,
            floor0_late: None,
            floor_probed: false,
            reserve: Box::new(ReserveController::new()),
            plan_kind: PacePlan::GpuEnd,
            path: PacePath::WINDOWED,
            gpu: Box::new(GpuTimes::new()),
            gpu_predicted: None,
            gpu_unwarmed: Box::new(GpuTimes::new()),
            gpu_unwarmed_predicted: None,
            unwarmed_run: 0,
            unwarmed_ids: 0,
            after_unwarmed: false,
            after_repeat: false,
            prewarm_from_ns: 0,
            last_called_id: None,
            gpu_from_id: 0,
            gpu_ref: None,
            gpu_ref_from: Box::new([0; GPU_REF_FRAMES as usize]),
            gpu_ref_len: 0,
            fixed_lead_ns: None,
            judge_rank_arm: None,
            counts: PaceCounts::default(),
            prewarm_gate: PrewarmGate::default(),
            #[cfg(test)]
            prewarm_gate_open: false,
        }
    }

    /// Plan the call lead by `plan` (the GPU-end plan by default). A change
    /// follows the display's reserve key for that plan.
    pub fn set_plan(&mut self, plan: PacePlan) {
        if plan != self.plan_kind {
            self.plan_kind = plan;
            self.keep_alive_e = None;
            self.hold_in_flight();
            self.follow_key();
        }
    }

    /// A measurement arm (F-281), not the product: the GPU-end plan's judge
    /// compares a late frame with the `rank`-th least clean GPU end lead of
    /// the lead window ([`crate::ReserveController::set_judge_rank`]) on
    /// every display, in place of each display's
    /// ([`PaceDisplay::judge_rank`]). Kept across display moves.
    pub fn set_judge_rank(&mut self, rank: u8) {
        self.judge_rank_arm = Some(rank);
        self.reserve.set_judge_rank(rank);
    }

    /// How the call lead is planned.
    pub const fn plan(&self) -> PacePlan {
        self.plan_kind
    }

    /// A measurement arm, not the product: hold the plan's learned quantity
    /// at `lead_ns` (m on the call-lead plans, for every frame; E on the
    /// GPU-end plan, for each frame it plans from a prediction), or learn
    /// it again (`None`). The reserve still reads every landing; only the
    /// plans ignore it. Kept across display moves.
    pub const fn set_fixed_lead(&mut self, lead_ns: Option<i64>) {
        self.fixed_lead_ns = lead_ns;
    }

    /// The window's frames now take `path` to the glass (full screen or on
    /// the desktop). Another path is another surface: the G-times start
    /// again, the GPU-end plan follows that path's key (its E is kept per
    /// path), and the floor is read again (rule 4): the frames in flight
    /// are the old path's, and `path`'s own lowest floor comes back with
    /// it.
    pub fn set_path(&mut self, path: PacePath) {
        if path != self.path {
            self.leave_path(path);
            self.path = path;
            self.clear_gpu();
            self.hold_in_flight();
            self.follow_key();
        }
    }

    /// The floor's side of a move to `path` (rule 4). The path left keeps
    /// its lowest floor once its startup probes and their confirmation
    /// have run and no skip is draining (a probe's reading still to come
    /// could lower it), bar a recheck of that floor; a lowest the ladder
    /// set, once no confirmation is out, draining or not, with where its
    /// recheck stood (a running one's verdict goes with the path's frames:
    /// it is kept armed). Over a lowering not yet confirmed it keeps the
    /// lowest before it, its recheck brought back ([`Recheck::brought_back`]:
    /// one done, or none, armed for one; F-829). Left sooner, it
    /// keeps no older lowest than the one the window stands on (F-708
    /// mid-drain: an older, lower one came back with it), and over a
    /// lowering none at all, so it starts with startup probes on its
    /// return (F-829). The frames in flight
    /// are marked as its own, so no floor reads them; the floor starts
    /// again at the first frame planned on `path`, and so do the probes. A
    /// probe due on the path left (startup, ladder, confirming or a
    /// recheck) is dropped, counted with those dropped after idle: it
    /// tested that path; a plan held past targets for its skip moves back
    /// by them ([`Plan::skip_moved`]), and a wake that finds the moved-back
    /// start passed takes the plan as it was before the move while that
    /// start is on time and its target no later than the clock's plan (no
    /// replan is counted), else plans again from the clock, counted in
    /// `counts.replans` like any late wake. `path`
    /// takes back the lowest floor it kept, or with none starts with
    /// startup probes. Rare, and out of line: the loop's steady code stays
    /// as it was.
    #[cold]
    #[inline(never)]
    fn leave_path(&mut self, path: PacePath) {
        // A lowest not yet confirmed is not kept: the one before it is
        // (F-805), its recheck brought back as a rise's restore brings it
        // (F-829: a real lowering the change cut off comes back with a
        // queue only a recheck drains). Whether it is settled is read from
        // the recheck as it stood.
        self.keep_alive_e = None;
        let (lowest, recheck, lowered) = match self.lowered_from.take() {
            Some((old, recheck, _)) => (Some(old), recheck, true),
            None => (self.base, self.recheck, false),
        };
        // A recheck due tests a lowest floor already settled, and a lowest
        // the ladder set is settled with a skip draining (F-708 mid-drain).
        // A startup lowest brought back over a refuted lowering, or over
        // one a path change cut off, holds one too (F-805, F-829): its
        // probes and their confirmation have run, so it is kept as
        // settled, as a ladder-set one is. A full-screen startup lowest
        // above 0 holds one from its settle (F-1078), so it is kept from
        // there, the confirming probe's frames still draining or unjudged:
        // probes only lower, so it is a refresh too deep at worst, and the
        // path's return rechecks it within a second.
        let settled = self.confirm_at.is_none()
            && (recheck.is_some()
                || (self.judge_from.is_none()
                    && (self.skip_due == 0 || self.probe_due == Some(ProbeKind::Recheck))));
        let base = lowest.and_then(|base| i8::try_from(base).ok());
        match base {
            Some(base) if settled => {
                let recheck = if lowered {
                    Some(Recheck::brought_back(recheck))
                } else {
                    recheck.map(Recheck::paused)
                };
                self.keep_path_base(self.path, base, recheck);
            }
            // A lowering cut off before it settled keeps no lowest: the
            // window stands on the lowering's, and the one before it would
            // come back with no recheck to drain a queue (F-829).
            _ => self.forget_path_base(self.path, if lowered { None } else { base }),
        }
        for lead in self.in_flight_leads() {
            lead.left_path = true;
        }
        self.floor_left = true;
        // With a probe due, the skip due is the probe's alone: the probe
        // rule runs only with no skip due. A plan held past targets for it
        // moves back (F-508 council F2, round 2): its start, if not yet
        // passed, aims where it did before the probe, at the old path's
        // lead (as F-708 keeps any held plan, unless it was at the ceiling
        // for a check: led again on the new path); passed, the late wake
        // takes the plan as it was before the move while that start is on
        // time and its target no later than the clock's plan, else plans
        // again from the clock, led on the new path ([`Self::restored`];
        // F-508 council round 3: from the clock alone, the wait's last
        // 3/4 T - m lands a refresh after the plan kept as it was). The
        // move back uses the period learned now, the move the period then:
        // a few nanoseconds a refresh, so the target is near, not exact. One the
        // skip led after idle goes: moved back it would keep a cold lead on
        // a target no longer after idle (a skip of one reaches the floor-0
        // edge on an anchor half a refresh off, see `need`). One held
        // before the skip came due is still good.
        if self.probe_due.take().is_some() {
            self.counts.dropped_after_idle += self.skip_due;
            self.skip_due = 0;
            if let Some(plan) = self.plan.as_mut().filter(|plan| plan.skip_moved > 0) {
                if plan.after_idle {
                    self.plan = None;
                } else {
                    let back = u64::from(plan.skip_moved).saturating_mul(self.grid.period_ns());
                    plan.target_ns = plan.target_ns.saturating_sub(back);
                    plan.start_ns = plan.start_ns.saturating_sub(back);
                    plan.call_ns = plan.call_ns.saturating_sub(back);
                    plan.moved_back = plan.skip_moved;
                    plan.skip_moved = 0;
                }
            }
        }
        self.probe_at = None;
        self.probe_gap_ns = PROBE_FIRST_GAP_NS;
        self.recheck_at = None;
        self.confirm_at = None;
        self.floor_probed = false;
        let kept = self
            .path_bases
            .iter()
            .flatten()
            .find(|&&(kept, ..)| kept == path)
            .copied();
        self.base = kept.map(|(_, base, _)| i64::from(base));
        self.lone_below = None;
        self.recheck = kept.and_then(|(.., recheck)| recheck);
        // A full-screen path decides per entry whether it is direct (the
        // panel's 2026-12-11 runs, 43 % of entries composited): a lowest
        // above 0 it takes back is rechecked soon, its rechecks before
        // done, armed at a doubled wait, or none (F-1078). A kept recheck
        // is never running (`Recheck::paused`).
        if path.full_screen && self.base.is_some_and(|base| base > 0) {
            self.recheck = Some(Recheck::FULL_SCREEN);
        }
        self.startup = None;
    }

    /// Keep `base` as `path`'s lowest floor, in its own slot or the next,
    /// with where its `recheck` stood (`None`: the ladder did not set it,
    /// and no lowering refuted or cut off by a path change armed one).
    fn keep_path_base(&mut self, path: PacePath, base: i8, recheck: Option<Recheck>) {
        // A lowest of 0 holds no recheck (F-1078).
        let recheck = recheck.filter(|_| base > 0);
        let slot = self
            .path_bases
            .iter()
            .position(|kept| kept.is_some_and(|(kept, ..)| kept == path))
            .unwrap_or_else(|| {
                let next = usize::from(self.path_bases_next);
                self.path_bases_next = ((next + 1) % PATH_BASES) as u8;
                next
            });
        self.path_bases[slot] = Some((path, base, recheck));
    }

    /// Forget `path`'s kept lowest floor unless it is `base`: a path left
    /// before its lowest settled keeps no older one the window has not
    /// stood on since (F-708 mid-drain). `None` forgets it, whatever it
    /// is: a path left over a lowering not yet settled (F-829).
    fn forget_path_base(&mut self, path: PacePath, base: Option<i8>) {
        for kept in &mut self.path_bases {
            if kept.is_some_and(|(kept, lowest, _)| kept == path && Some(lowest) != base) {
                *kept = None;
            }
        }
    }

    /// The leads of the frames in flight: the next plan's, the started
    /// frame's and those of the frames waiting for their readings.
    fn in_flight_leads(&mut self) -> impl Iterator<Item = &mut Lead> {
        self.unread
            .iter_mut()
            .flatten()
            .map(|frame| &mut frame.lead)
            .chain(self.pending.as_mut().map(|pending| &mut pending.lead))
            .chain(self.plan.as_mut().map(|plan| &mut plan.lead))
    }

    /// The frames planned on the key being left (the next plan, the started
    /// frame and those waiting for their readings) are held: their landings
    /// move nothing on an end-lead key followed next, not even a miss of a
    /// lead held at the old key's call minimum. A call-lead key reads them
    /// as its own after a plan change; after a path change no key reads
    /// them ([`Self::leave_path`]).
    fn hold_in_flight(&mut self) {
        for lead in self.in_flight_leads() {
            lead.held = true;
            lead.held_at_minimum = false;
        }
        // A rise read on the key being left, and a lead suspected there,
        // are not the next key's. A frame called at the ceiling for a check
        // keeps its mark: the reserve does not read it. So does a recheck's
        // frame, and the recheck's frames still to plan are led as any
        // (F-780 (d)): a held plan led deep is led again.
        self.check = None;
        self.suspect = None;
        self.kept_check = None;
        self.floor0_late = None;
        self.rise = None;
        self.recheck_frames = 0;
    }

    /// One frame's G-time: from its submit's return to its GPU end (by
    /// default the latest end of the frame's own command buffers, else a
    /// sentinel committed after it: kui-host's `gpu_completion`), as a
    /// later frame's present read it. It joins the prediction, unless the
    /// frame was called before the G-times were last cleared, or started
    /// with its GPU unwarmed (it joins the unwarmed frames' then, F-841,
    /// as their excess over the warmed prediction, and the warmed one too
    /// while there is none or once a ring of them came with no warmed
    /// frame), and, while the frame waits for its reading, the frame (rule
    /// 5).
    pub fn on_gpu_time(&mut self, frame_id: u64, gpu_ns: u64) {
        if let Some(frame) = self
            .unread
            .iter_mut()
            .flatten()
            .find(|frame| frame.id == frame_id)
        {
            frame.gpu_ns = Some(gpu_ns);
        }
        // The frame's warmth bit, spent here: a frame never called (an
        // unpaced one) reads none of an earlier frame's. A warmed stream
        // keeps none set.
        let mut unwarmed = false;
        if self.unwarmed_ids != 0 {
            let bit = 1 << (frame_id % 64);
            unwarmed = self.unwarmed_ids & bit != 0;
            self.unwarmed_ids &= !bit;
        }
        if frame_id < self.gpu_from_id {
            return;
        }
        if unwarmed {
            if self.unwarmed_gpu_time(gpu_ns) {
                return;
            }
        } else {
            self.unwarmed_run = 0;
        }
        self.gpu.push(gpu_ns);
        self.gpu_predicted = self.gpu.predict();
        if self.gpu_ref.is_none()
            && let Some(prediction) = self.gpu_predicted
        {
            self.gpu_ref_from[self.gpu_ref_len] = prediction.predicted_ns;
            self.gpu_ref_len += 1;
            if self.gpu_ref_len == self.gpu_ref_from.len() {
                self.gpu_ref = Some(order_statistic(&mut self.gpu_ref_from[..], 500));
            }
        }
    }

    /// An unwarmed frame's G-time ([`Self::on_gpu_time`]): it joins the
    /// unwarmed frames' prediction as its excess over the warmed one, so a
    /// step in the G-time moves both. Whether it stays apart: it joins the
    /// warmed prediction too while there is none (a stream never warmed is
    /// predicted from its own), and once [`GPU_TIMES`] have come with no
    /// warmed one between (the warmed one would freeze). Out of line: a
    /// warmed stream never comes here.
    #[cold]
    #[inline(never)]
    fn unwarmed_gpu_time(&mut self, gpu_ns: u64) -> bool {
        let Some(warm) = self.gpu_predicted else {
            return false;
        };
        self.gpu_unwarmed
            .push(gpu_ns.saturating_sub(warm.predicted_ns));
        self.gpu_unwarmed_predicted = self.gpu_unwarmed.predict();
        self.unwarmed_run = self.unwarmed_run.saturating_add(1);
        (self.unwarmed_run as usize) < GPU_TIMES
    }

    /// The GPU time predicted for the next frame; `None` while fewer than
    /// [`crate::GPU_KNOWN_MIN`] are known on this display and path.
    pub fn gpu_prediction(&self) -> Option<u64> {
        self.gpu_predicted.map(|prediction| prediction.predicted_ns)
    }

    /// The GPU time predicted for a frame that finds the GPU asleep
    /// ([`Warmth::Unwarmed`], F-841): [`Self::gpu_prediction`] plus the
    /// unwarmed frames' excess, or [`UNWARMED_GPU_PRIOR`] until their own are
    /// known; the warmed prediction alone after twice [`GPU_TIMES`] unwarmed
    /// G-times in a row, as their plan. For the host's guess at when such a
    /// frame leaves the GPU (F-841 D3), so while [`Self::prewarm`] is on: off,
    /// every frame is told warm and the warmed prediction is the sleeping
    /// frames' already (moved at the switch off), and this would add the
    /// excess twice. `None` with no warmed prediction.
    pub fn unwarmed_gpu_prediction(&self) -> Option<u64> {
        self.unwarmed_prediction()
            .map(|prediction| prediction.predicted_ns)
    }

    /// Forget the G-times: a new display or path. The G-times of frames
    /// called before now, still to come, are left out.
    const fn clear_gpu(&mut self) {
        self.gpu.clear();
        self.gpu_predicted = None;
        self.gpu_unwarmed.clear();
        self.gpu_unwarmed_predicted = None;
        self.unwarmed_run = 0;
        self.gpu_ref = None;
        self.gpu_ref_len = 0;
        self.gpu_from_id = match self.last_called_id {
            Some(id) => id.saturating_add(1),
            None => 0,
        };
    }

    /// Follow the display's reserve key for the plan: the GPU-end plan's
    /// names the path, the call-lead plans' the desktop's (their m is the
    /// display's, as before ADR-050).
    fn follow_key(&mut self) {
        let Some(display) = self.display else {
            return;
        };
        let period = Duration::from_nanos(display.period_ns);
        let mut key = ReserveKey {
            display: display.id,
            frame_latency: display.drawables() - 1,
            path: PacePath::WINDOWED,
        };
        match self.plan_kind {
            PacePlan::GpuEnd => {
                key.path = self.path;
                self.reserve.follow_end_lead(key, period);
            }
            PacePlan::Call | PacePlan::OneSided => {
                self.reserve.follow_paced(key, period);
            }
        }
    }

    /// The window is on `display`. A new display, or a new rate or kind on
    /// the same one, seeds the glass offset (`seed_glass`, rule 8), resets
    /// the grid, the floor, the skip state, the unread frames and the
    /// G-times, sets the GPU-end judge's rank for it
    /// ([`PaceDisplay::judge_rank`], unless an arm holds it), and follows
    /// the display's reserve key (its lead is kept per display). Returns
    /// the drawables the host gives the layer.
    pub fn follow(&mut self, display: PaceDisplay) -> u32 {
        if self.display != Some(display) {
            self.seed_glass(display);
            self.display = Some(display);
            self.grid = PresentedGrid::new(display.period_ns);
            self.unread = [None; UNREAD_SLOTS];
            self.unread_next = 0;
            self.pending = None;
            self.plan = None;
            self.last_target_ns = None;
            self.skip_due = 0;
            self.judge_from = None;
            self.moved = None;
            self.moved_waiting = None;
            self.moves_in_row = 0;
            self.window.clear();
            self.rise = None;
            self.shallow = None;
            self.base = None;
            self.lone_below = None;
            self.lowered_from = None;
            self.keep_alive_e = None;
            self.path_bases = [None; PATH_BASES];
            self.path_bases_next = 0;
            self.floor_left = false;
            self.startup = None;
            self.probe_at = None;
            self.probe_gap_ns = PROBE_FIRST_GAP_NS;
            self.recheck_at = None;
            self.recheck = None;
            self.recheck_frames = 0;
            self.confirm_at = None;
            self.probe_due = None;
            self.check = None;
            self.suspect = None;
            self.kept_check = None;
            self.floor0_late = None;
            self.floor_probed = false;
            self.clear_gpu();
            let rank = match self.judge_rank_arm {
                Some(rank) => rank,
                None => display.judge_rank(),
            };
            self.reserve.set_judge_rank(rank);
            self.follow_key();
        }
        display.drawables()
    }

    /// The glass offset for the grid `display` starts (F-667, rule 8), set
    /// before [`Self::follow`] clears the floor: a depth in whole refreshes
    /// times its period, held until its floor is read. The depth read here
    /// is the floor, no deeper than `base` once the startup probes have set
    /// one (a floor above it can be a queue's, or a transient's); where no
    /// floor is read, the held offset in whole refreshes (rounded down)
    /// stands for it. The display left keeps that depth for its key at its
    /// period ([`ReserveController::learn_depth`]) once it is settled: a
    /// base set and checked by the confirmation probe, and no path change
    /// waiting for its first reading (before these, the floor can be a
    /// queue's, or the old path's). On the same display (a new rate or
    /// kind) the seed is the depth on the new period; on a display whose
    /// key was learned at the new period, that depth; on any other, one
    /// refresh, or none where the depth is 0 (a display's depth in
    /// refreshes is not known before its floor, nor at another rate than
    /// it was read at; one refresh is the least a composited display shows
    /// a frame). On the same display with no floor read since the last
    /// change (a move told display first, then its rate), a depth learned
    /// there at the new rate is taken over the held offset's (not after the
    /// slots). A low offset errs late, which keeps a present deadline's
    /// frame at or after it ([`Self::present_target`]; once the new grid
    /// has a presented time, rule 8's exception before); a high one put it
    /// before. Onto the slots, which sample at their targets, 0; after them
    /// the offset stays 0 and slews up, where a learned depth would jump
    /// the samples ahead. The floor window, `rise` and `base` are never
    /// seeded.
    #[cold]
    #[inline(never)]
    fn seed_glass(&mut self, display: PaceDisplay) {
        let held_ns = self.glass.offset_ns;
        let base = self.base.map(|base| base.max(0).unsigned_abs());
        let floor = self.window.floor().map(|floor| {
            let floor = floor.max(0).unsigned_abs();
            base.map_or(floor, |base| floor.min(base))
        });
        let depth = floor.unwrap_or_else(|| {
            held_ns
                .checked_div(self.grid.period_ns())
                .unwrap_or_default()
        });
        // Settled: a base the startup probes set and the confirmation
        // probe has checked, and no path change waiting for its first
        // reading.
        let settled = base.is_some() && self.confirm_at.is_none() && !self.floor_left;
        if let (Some(left), Some(floor), true) = (self.display, floor, settled) {
            let floor = u8::try_from(floor).unwrap_or(u8::MAX);
            self.reserve
                .learn_depth(self.depth_key(left), left.period_ns, floor);
        }
        // Onto the slots, every depth is times a period of 0.
        let period_ns = display.period_ns;
        self.glass.offset_ns = match self.display {
            Some(left) if left.period_ns == 0 => held_ns,
            Some(left) if left.id == display.id => {
                // No floor read since the last change: a depth learned at
                // the new rate says more than the held offset (a move told
                // display first, then its rate); not after the slots, where
                // the offset stays 0 and slews up.
                let learned = (floor.is_none() && held_ns > 0)
                    .then(|| self.reserve.depth(self.depth_key(display), period_ns))
                    .flatten();
                learned.map_or(depth, u64::from).saturating_mul(period_ns)
            }
            _ => match self.reserve.depth(self.depth_key(display), period_ns) {
                Some(learned) => u64::from(learned).saturating_mul(period_ns),
                None => depth.min(1).saturating_mul(period_ns),
            },
        };
    }

    /// The key a glass depth is learned on ([`Self::seed_glass`]): the
    /// display, its drawables and the window's path, as the GPU-end plan's
    /// reserve key.
    const fn depth_key(&self, display: PaceDisplay) -> ReserveKey {
        ReserveKey {
            display: display.id,
            frame_latency: display.drawables() - 1,
            path: self.path,
        }
    }

    /// Whether the host is to wake the GPU ahead of the frame it plans next,
    /// at `now_ns` (F-856): read once a planned frame, when the host arms
    /// its wake, and again when an unwarmed frame is planned again (the
    /// re-plan may have switched it off). One load and one compare.
    ///
    /// Off for [`PREWARM_FIRST_GAP`] once the repeats its unwarmed frames
    /// cost come more than one in [`PREWARM_TRIP_SHARE`] of the frames
    /// planned with it on within [`PREWARM_TRIP_SPAN`],
    /// [`PREWARM_TRIP_REPEATS`] at the least
    /// ([`Self::decide_with`]); then on again by itself, the wait doubled up
    /// to [`PREWARM_MAX_GAP`] when it trips again within the span. Off for
    /// as long as the host's switch is ([`Self::set_prewarm`]). While off,
    /// the host wakes nothing and tells every frame [`Warmth::Warm`]: the
    /// plan the pacer had before the pre-warm, the GPU's late start in the
    /// prediction. A frame armed before it went off and told
    /// [`Warmth::Unwarmed`] after is planned warm too.
    #[inline]
    #[must_use]
    pub const fn prewarm(&self, now_ns: u64) -> bool {
        now_ns >= self.prewarm_from_ns
    }

    /// The host's switch for the pre-warm (F-856), at `now_ns`: the
    /// window's [`GpuPrewarm`], whether it has a pre-warm, the system's power
    /// setting; set when one changes, and at the window's start. Off,
    /// [`Self::prewarm`] stays off until it is on again, and the repeats
    /// counted are dropped; on, it follows the repeats again, counted from
    /// `now_ns`, a trip's wait still running. On while on, the counting
    /// starts at `now_ns` if it has no start yet and no trip's wait runs (the
    /// first on after one reads its frames first), the repeats counted before
    /// it dropped, as at an on from off: a window older than the span counts
    /// the span's frames, not all of its own.
    ///
    /// Switched off while the pre-warm is on, the frames about to come find
    /// the GPU asleep and are told warm: the warmed prediction is moved to
    /// the unwarmed one at once, so they are not GPU misses while the G-times
    /// follow. Switched off while a trip holds it off, the trip moved it
    /// already: moved again, it would lead the next frames an unwarmed excess
    /// too long.
    pub fn set_prewarm(&mut self, allowed: bool, now_ns: u64) {
        if !allowed {
            if self.prewarm_from_ns != u64::MAX {
                let on = self.prewarm(now_ns);
                self.prewarm_from_ns = u64::MAX;
                self.prewarm_gate.held = 0;
                if on {
                    self.prewarm_lost();
                }
            }
        } else if self.prewarm_from_ns == u64::MAX {
            self.prewarm_from_ns = self.prewarm_gate.rearm_ns.unwrap_or(0);
            self.prewarm_counted_from(now_ns);
        } else if self.prewarm_gate.since.is_none() && self.prewarm(now_ns) {
            let called = self.last_called_id.unwrap_or(0);
            let gate = &mut self.prewarm_gate;
            let frame = gate.on_frame(now_ns, called);
            gate.held = 0;
            gate.since = Some(PrewarmMark {
                at_ns: now_ns,
                frame,
                wait_ns: 0,
            });
        }
    }

    /// The gate counts from `now_ns` (F-856): the host's switch on, the
    /// repeats before it dropped at its off. A trip's wait still running is
    /// cut out from here; one that ended while the switch was off, and its
    /// frames, are before the count.
    fn prewarm_counted_from(&mut self, now_ns: u64) {
        let called = self.last_called_id.unwrap_or(0);
        let wait_ns = self.prewarm_from_ns.saturating_sub(now_ns);
        let gate = &mut self.prewarm_gate;
        gate.off_from = (wait_ns > 0).then_some((now_ns, called));
        gate.since = Some(PrewarmMark {
            at_ns: now_ns,
            frame: called.saturating_sub(gate.off_frames),
            wait_ns,
        });
    }

    /// What to do at `now_ns`, for a frame whose work from its start to
    /// its present call takes `work_ns` (the host's estimate).
    pub fn decide(&mut self, now_ns: u64, work_ns: u64) -> PaceDecision {
        self.decide_with(now_ns, work_ns, None, Warmth::Warm)
    }

    /// [`Self::decide`], for the frame a present deadline wants when one
    /// is all the demand (`present_ns`: a frame on the glass at or after
    /// it, F-446; before the grid has a presented time, up to its call lead
    /// early, rule 8). That frame holds no plan: it is solved again at every
    /// decide, aimed at the first target whose glass is at or after the
    /// deadline ([`Self::present_start`]), and while its start is ahead
    /// the answer is `WaitUntil` of it with no write (a plan held for
    /// other demand is dropped). So a reading, a GPU time or a path change
    /// in the wait moves it, and demand that leaves leaves nothing behind.
    /// A skip or rise check due is solved with it (the refreshes its
    /// target leaves empty after the newest started frame's count as
    /// skipped), and a skip's, probe's or check's writes are taken when it
    /// starts, as any frame's. Woken past its start's tolerance, it takes
    /// the next target it can still make and waits for that start (no
    /// replan is counted).
    #[inline]
    pub fn decide_for(
        &mut self,
        now_ns: u64,
        work_ns: u64,
        present_ns: Option<u64>,
    ) -> PaceDecision {
        self.decide_with(now_ns, work_ns, present_ns, Warmth::Warm)
    }

    /// [`Self::decide_for`], for a frame whose GPU work reaches the GPU
    /// `warmth` (F-841). Each `WaitUntil` is the earliest the frame can
    /// start: the window loop marks it so on its link, and the host wakes
    /// the GPU just before it. An unwarmed frame on the GPU-end plan is
    /// led, at its start, at the unwarmed frames' G-time (their own
    /// prediction, else the warmed one plus [`UNWARMED_GPU_PRIOR`]): its
    /// start and call come sooner by that lead's excess over its own. That
    /// start passed, it is planned again, led so, for the first refresh it
    /// can make: a refresh later on the glass, not a miss
    /// ([`PaceCounts::unwarmed_replans`]). Started on its target, its GPU
    /// would end the excess late, and E keeps no such spare. A present
    /// deadline's frame keeps the deadline's target and its lead. The frame
    /// after an unwarmed one, or after one planned again for an unwarmed
    /// lead, is led so from its plan while its start allows, so a run of
    /// them is planned again once. A measurement arm's fixed lead, and the
    /// other plans, read every frame as warm. A warm frame after a warm one
    /// pays a few flag tests and stores, and the warmth bit at its present
    /// call.
    pub fn decide_with(
        &mut self,
        now_ns: u64,
        work_ns: u64,
        present_ns: Option<u64>,
        warmth: Warmth,
    ) -> PaceDecision {
        if self.display.is_none_or(|display| display.period_ns == 0) {
            return PaceDecision::NoDisplay;
        }
        if self.pending.is_some_and(|pending| !pending.called) {
            return PaceDecision::WaitForPresent;
        }
        let (mut plan, waited) = match present_ns {
            None => (self.plain_plan(now_ns, work_ns), 0),
            Some(present_ns) => {
                self.plan = None;
                let (plan, _) = self.present_plan_of(now_ns, work_ns, present_ns);
                let start_ns = self.present_start_of(plan);
                if now_ns < start_ns {
                    return PaceDecision::WaitUntil(start_ns);
                }
                self.present_plan(now_ns, work_ns, present_ns)
            }
        };
        // A present deadline's start was solved above, with its skip and
        // ceiling: it is due, and holds no plan past this decide.
        debug_assert!(
            present_ns.is_none()
                || (now_ns >= plan.start_ns
                    && self.pending.is_none_or(|pending| now_ns >= pending.call_ns)
                    && (plan.after_idle || waited >= self.skip_due)),
            "a present deadline's frame starts at its solved start, its skip solved in"
        );
        if self.after_unwarmed
            && present_ns.is_none()
            && self.plan_kind == PacePlan::GpuEnd
            && !plan.led_unwarmed
        {
            plan = self.led_after_unwarmed(plan, now_ns, work_ns);
        }
        self.plan = Some(plan);
        if now_ns < plan.start_ns {
            return PaceDecision::WaitUntil(plan.start_ns);
        }
        if let Some(pending) = self.pending
            && now_ns < pending.call_ns
        {
            return PaceDecision::WaitUntil(pending.call_ns);
        }
        // A wake inside the wait's own spin, or half the work, is on time.
        let mut tolerance = (work_ns / 2).max(PACE_MAX_SPIN_NS);
        let unwarmed = warmth == Warmth::Unwarmed && self.leads_unwarmed(now_ns);
        let mut excess = false;
        if unwarmed {
            let led = self.led_unwarmed(plan, work_ns);
            if led.reserve_ns <= plan.reserve_ns {
                // Led so already, or no longer (for a measurement, at its
                // start lead or the ceiling): as it is.
                plan = led;
            } else if present_ns.is_none() {
                // Led longer, its start passed by the excess: planned again.
                // Its submit is where the warm start puts it, so its GPU
                // would end the excess late, past E's spare (E stops a step
                // from the edge): a reserve miss that steps E up for every
                // frame, the next frames queued a refresh deep behind it.
                // A present deadline's frame keeps the deadline's target and
                // its lead.
                plan = led;
                tolerance = 0;
                excess = true;
            } else {
                // It starts here on its warmed lead (counted for F-841
                // ruling (c)).
                self.counts.unwarmed_deadline_starts += 1;
            }
        }
        if now_ns > plan.start_ns.saturating_add(tolerance) {
            // The gate opened (or the host woke) too late for this refresh:
            // aim at the next one the frame can make, always ahead of now.
            // A frame planned again already starts at once (its call is
            // held to its instant), so a host that always wakes late, or
            // stalls, still makes every frame, on a refresh still ahead.
            // Not for a present deadline: its plan is solved from `now`
            // less the tolerance, and a target the solve moves on to is led
            // no more than the ceiling (3/4 T) longer, so its start is not
            // past. Were it reached, it is solved again and starts at once.
            debug_assert!(present_ns.is_none(), "a present deadline's late wake");
            // A plan a path change moved back is taken as it was before the
            // move while that start is on time: not a replan.
            if plan.moved_back > 0
                && let Some(kept) = self.restored(plan, now_ns, work_ns, tolerance)
            {
                plan = kept;
                self.counts.restores += 1;
                self.plan = Some(plan);
                // One planned again before it starts at once (rule 1), bar
                // one led longer for an unwarmed frame: not woken late.
                if (!plan.replanned || excess) && now_ns < plan.start_ns {
                    return PaceDecision::WaitUntil(plan.start_ns);
                }
            } else {
                let again = plan.replanned;
                plan = match present_ns {
                    Some(present_ns) => {
                        self.counts.replans += 1;
                        self.present_plan(now_ns, work_ns, present_ns).0
                    }
                    None if unwarmed => self.unwarmed_replan(now_ns, work_ns, excess),
                    None => self.plain_replan(now_ns, work_ns),
                };
                plan.replanned = true;
                self.plan = Some(plan);
                // A present deadline's holds no plan: it starts at once. One
                // planned again for an unwarmed lead waits for its start even
                // the second time: it was not woken late, and its next wake
                // finds it led.
                if (!again || excess) && present_ns.is_none() && now_ns < plan.start_ns {
                    return PaceDecision::WaitUntil(plan.start_ns);
                }
            }
        }
        self.plan = None;
        self.take_due(&plan);
        // Planned again for an unwarmed lead, it leaves a target empty, as a
        // skip does, and so may the frame right after it: their readings are
        // the shallow guard's (rule 4).
        let repeated = plan.replanned && plan.led_unwarmed;
        if repeated || self.after_repeat {
            self.unwarmed_gap(&mut plan.lead, plan.target_ns, repeated);
        }
        self.after_unwarmed = unwarmed || repeated;
        plan.lead.unwarmed = unwarmed;
        self.last_target_ns = Some(plan.target_ns);
        if plan.lead.is_check()
            && let Some(check) = self.check.as_mut()
        {
            check.planned = true;
        }
        // The floor as of the start, not of the plan: a reading in the
        // plan's wait is followed by this frame. A load: the window keeps
        // the floor its newest push read.
        self.glass = self.glass.solve(
            plan.target_ns,
            plan.after_idle,
            self.window.floor(),
            self.grid.period_ns(),
        );
        if warmth == Warmth::Unwarmed {
            self.unwarmed_started(unwarmed && plan.led_unwarmed);
        }
        let pending = Pending {
            target_ns: plan.target_ns,
            glass_ns: self.glass.glass_ns,
            call_ns: plan.call_ns,
            reserve_ns: plan.reserve_ns,
            on_grid: plan.on_grid,
            after_idle: plan.after_idle,
            lead: plan.lead,
            called: false,
        };
        self.pending = Some(pending);
        PaceDecision::Start(self.start_of(&pending))
    }

    /// When [`Self::decide_for`] starts the frame a present deadline
    /// `present_ns` wants, deciding at `now_ns` for `work_ns` of work:
    /// while that is ahead, it answers `WaitUntil` of it. With no write, so
    /// a host can park on it before anything else (F-446). `None` when it
    /// would not plan: no display, or the started frame's present call is
    /// not made.
    pub fn present_start(&self, now_ns: u64, work_ns: u64, present_ns: u64) -> Option<u64> {
        if self.display.is_none_or(|display| display.period_ns == 0)
            || self.pending.is_some_and(|pending| !pending.called)
        {
            return None;
        }
        let (plan, _) = self.present_plan_of(now_ns, work_ns, present_ns);
        Some(self.present_start_of(plan))
    }

    /// The start the host is given for `pending`.
    const fn start_of(&self, pending: &Pending) -> PaceStart {
        PaceStart {
            target_ns: pending.target_ns,
            glass_ns: pending.glass_ns,
            call_ns: pending.call_ns,
            reserve_ns: pending.reserve_ns,
            period_ns: self.grid.period_ns(),
            margin_ns: pending.lead.margin_ns,
            gpu_predicted_ns: pending.lead.gpu_predicted_ns,
            lead_held: pending.lead.held,
        }
    }

    /// The plan of a plain frame (no present deadline) deciding at
    /// `now_ns`: the one held, or one made now, with a skip or rise check
    /// due, and a recheck's deep lead (F-780 (d)), solved in as
    /// [`Self::present_plan_of`] solves them ([`Self::plain_moved`],
    /// F-508). No write but `plan_at`'s, and the reserve's warm schedule
    /// when a held plan whose check went, or one led deep whose recheck
    /// went (its verdict came, or it was dropped), is led again
    /// ([`Self::off_ceiling`]): a skip's, probe's and check's are taken,
    /// and a recheck's frame counted, when the frame starts
    /// ([`Self::take_due`]), so a plan a present deadline drops, or a late
    /// wake plans again, leaves them due (F-509).
    #[inline]
    fn plain_plan(&mut self, now_ns: u64, work_ns: u64) -> Plan {
        let plan = match self.plan {
            Some(plan) => plan,
            None => self.plan_at(now_ns, work_ns),
        };
        let checking = self.check.is_some_and(|check| !check.planned);
        if self.skip_due > 0 || checking || plan.lead.measure.is_some() || self.recheck_frames > 0 {
            return self.plain_moved(plan, now_ns, work_ns, checking);
        }
        plan
    }

    /// `plan`, which a path change moved back by [`Plan::moved_back`]
    /// refreshes and whose moved-back start the wake has passed, as it was
    /// before the move, if its start is still on time (`tolerance`) and its
    /// target is no later than the clock's plan ([`Self::plan_at`]): the
    /// target the plan kept as it was would take, at the path left's lead
    /// (F-508 council round 3). Planned from the clock alone, at the new
    /// path's ceiling, the frame would land a refresh later in the wait's
    /// last 3/4 T - m; while the moved-back start was on time the frame
    /// took it, a refresh sooner. So the frame aims at the earliest of the
    /// three. The clock bound holds it where the plan moved more than once
    /// (a held plan's skip can move it a refresh more after a half-refresh
    /// re-anchor) or the grid moved since; a target within an eighth of a
    /// refresh of the clock's is the same refresh, off by grid jitter, and
    /// stays the plan taken back: the same glass, started later at its own
    /// lead, so its input is fresher. Not on a target past the after-idle
    /// edge as the floor stands at the wake (the path left's, until a frame
    /// on the new path is read). Defensive, and not
    /// reached today (readings of frames on the path left change nothing,
    /// and no plan is held while an acquire move spends a skip): not with
    /// a skip or a rise check due, nor after a skip moved the plan again,
    /// which the clock solves. The move back used the period learned then,
    /// this the period now: a few nanoseconds a refresh. Rare (a path
    /// change in a probe's wait, woken late), and out of line: the late
    /// wake's code stays as it was.
    #[cold]
    #[inline(never)]
    fn restored(&self, plan: Plan, now_ns: u64, work_ns: u64, tolerance: u64) -> Option<Plan> {
        if self.skip_due > 0
            || self.check.is_some_and(|check| !check.planned)
            || plan.skip_moved > 0
        {
            return None;
        }
        let ahead = u64::from(plan.moved_back).saturating_mul(self.grid.period_ns());
        let kept = Plan {
            target_ns: plan.target_ns.saturating_add(ahead),
            start_ns: plan.start_ns.saturating_add(ahead),
            call_ns: plan.call_ns.saturating_add(ahead),
            moved_back: 0,
            ..plan
        };
        let on_time = now_ns <= kept.start_ns.saturating_add(tolerance);
        // The clock's target, and a tie's slack: one refresh, off by jitter.
        let clock = self.plan_at_past(now_ns, work_ns, self.idle_edge());
        let bound_ns = clock.target_ns + self.grid.period_ns() / 8;
        (on_time && kept.target_ns <= bound_ns && !self.after_idle(kept.target_ns)).then_some(kept)
    }

    /// A plain frame woken past its start's tolerance, planned again from
    /// the wake (rule 1), with a skip or check due, and a recheck's deep
    /// lead, solved in.
    #[inline]
    fn plain_replan(&mut self, now_ns: u64, work_ns: u64) -> Plan {
        self.counts.replans += 1;
        self.replan_at(now_ns, work_ns)
    }

    /// [`Self::plain_replan`] from `now_ns`, not counted.
    #[inline]
    fn replan_at(&mut self, now_ns: u64, work_ns: u64) -> Plan {
        let replan = self.plan_at(now_ns, work_ns);
        let checking = self.check.is_some_and(|check| !check.planned);
        if self.skip_due > 0 || checking || self.recheck_frames > 0 {
            return self.plain_moved(replan, now_ns, work_ns, checking);
        }
        replan
    }

    /// An unwarmed frame woken past its start as [`Self::led_unwarmed`]
    /// leads it (F-841), planned again: from the wake moved on by that
    /// lead's excess over the warmed one ([`Self::unwarmed_excess_ns`]),
    /// so the first target the warm lead makes from there is the first the
    /// unwarmed lead makes from the wake, and then led so. Counted with the
    /// replans, and with the unwarmed ones when that lead's `excess` put
    /// its start past (not a late wake). Out of line: a warmed frame never
    /// comes here.
    #[cold]
    #[inline(never)]
    fn unwarmed_replan(&mut self, now_ns: u64, work_ns: u64, excess: bool) -> Plan {
        self.counts.replans += 1;
        let from = now_ns.saturating_add(self.unwarmed_excess_ns());
        let replan = self.replan_at(from, work_ns);
        let led = self.led_unwarmed(replan, work_ns);
        // Counted after it is planned: a trip moves the warmed prediction
        // to the unwarmed one, and this frame was led for it already.
        if excess {
            self.counts.unwarmed_replans += 1;
            self.prewarm_repeat(now_ns);
        }
        led
    }

    /// Whether a frame told [`Warmth::Unwarmed`] at `now_ns` is led for it:
    /// on the GPU-end plan with no fixed lead (a measurement arm's reads
    /// every frame as today's), while the pre-warm is on. One the host armed
    /// before the pre-warm went off sleeps as the frames after it do, the
    /// warmed prediction moved to the unwarmed one for them: planned warm,
    /// it is not led the excess twice (F-856). Out of line: a warmed frame
    /// never comes here.
    #[cold]
    #[inline(never)]
    fn leads_unwarmed(&self, now_ns: u64) -> bool {
        self.plan_kind == PacePlan::GpuEnd && self.fixed_lead_ns.is_none() && self.prewarm(now_ns)
    }

    /// An unwarmed frame read as a GPU miss at `at_ns` (F-841 ruling (c)):
    /// counted, and a repeat for the gate (F-856). Out of line with its
    /// count: a warmed stream never comes here.
    #[cold]
    #[inline(never)]
    fn unwarmed_gpu_miss(&mut self, at_ns: u64) {
        self.counts.unwarmed_gpu_misses += 1;
        self.prewarm_repeat(at_ns);
    }

    /// One repeat the pre-warm's unwarmed frames cost, at `at_ns` (F-856):
    /// an unwarmed frame planned again for its longer lead, or read as a GPU
    /// miss. More than one in [`PREWARM_TRIP_SHARE`] of the frames planned
    /// with it on within [`PREWARM_TRIP_SPAN`], [`PREWARM_TRIP_REPEATS`] at
    /// the least
    /// ([`PrewarmGate::over_share`]), switch the pre-warm off
    /// ([`Self::prewarm`]) until the re-arm: [`PREWARM_FIRST_GAP`] later,
    /// doubled for a trip within the span of the re-arm before it, up to
    /// [`PREWARM_MAX_GAP`]. The repeats stay counted through the trip; the
    /// frames of its wait do not count in the share. One while it is off (a
    /// frame the host armed before the trip, read later) counts nothing. Out
    /// of line: a warmed stream never comes here.
    #[cold]
    #[inline(never)]
    fn prewarm_repeat(&mut self, at_ns: u64) {
        #[cfg(test)]
        if self.prewarm_gate_open {
            return;
        }
        if at_ns < self.prewarm_from_ns {
            return;
        }
        let called = self.last_called_id.unwrap_or(0);
        let gate = &mut self.prewarm_gate;
        let frame = gate.on_frame(at_ns, called);
        let slot = usize::from(gate.next);
        gate.repeats[slot] = PrewarmMark {
            at_ns,
            frame,
            wait_ns: 0,
        };
        gate.next = ((slot + 1) % PREWARM_RING) as u8;
        gate.held = gate.held.saturating_add(1).min(PREWARM_RING as u8);
        #[cfg(test)]
        {
            gate.counted += 1;
        }
        if !gate.over_share(at_ns, frame) {
            return;
        }
        let failed = gate
            .rearm_ns
            .is_some_and(|rearm| at_ns < rearm.saturating_add(PREWARM_TRIP_SPAN_NS));
        gate.doublings = if failed {
            (gate.doublings + 1).min(PREWARM_DOUBLINGS)
        } else {
            0
        };
        let wait = PREWARM_FIRST_GAP_NS << gate.doublings;
        let rearm = at_ns.saturating_add(wait);
        gate.rearm_ns = Some(rearm);
        gate.newest().wait_ns = wait;
        gate.off_from = Some((at_ns, called));
        self.prewarm_from_ns = rearm;
        self.counts.prewarm_offs += 1;
        self.counts.prewarm_failed_rearms += u64::from(failed);
        self.prewarm_lost();
    }

    /// The pre-warm switched off from on (F-856): the frames about to come
    /// find the GPU asleep and are told warm, so the warmed prediction moves
    /// at once to the unwarmed frames' ([`Self::unwarmed_prediction`]),
    /// pushed [`GPU_RISE_FRAMES`] times: the median the prediction is at
    /// least is then theirs until their own G-times come. Before, the frames
    /// until the warmed ring followed were GPU misses. Nothing moves off the
    /// GPU-end plan (no frame is planned unwarmed there), with no warmed
    /// prediction, or when the warmed one holds only unwarmed G-times
    /// already (twice [`GPU_TIMES`] in a row). Out of line.
    #[cold]
    #[inline(never)]
    fn prewarm_lost(&mut self) {
        if self.plan_kind != PacePlan::GpuEnd || self.unwarmed_run as usize >= 2 * GPU_TIMES {
            return;
        }
        let Some(cold) = self.unwarmed_prediction() else {
            return;
        };
        for _ in 0..GPU_RISE_FRAMES {
            self.gpu.push(cold.predicted_ns);
        }
        self.gpu_predicted = self.gpu.predict();
    }

    /// A frame started with its GPU unwarmed ([`Warmth::Unwarmed`]), `led`
    /// for it (not a measurement's frame, nor a present deadline's on its
    /// warmed lead): counted, and when led on [`UNWARMED_GPU_PRIOR`] (no
    /// unwarmed G-time of its own known yet, F-841 ruling (d)), counted so.
    /// Out of line: a warmed stream never comes here.
    #[cold]
    #[inline(never)]
    const fn unwarmed_started(&mut self, led: bool) {
        self.counts.unwarmed_starts += 1;
        let on_prior = self.gpu_predicted.is_some()
            && self.gpu_unwarmed_predicted.is_none()
            && (self.unwarmed_run as usize) < 2 * GPU_TIMES;
        if led && on_prior {
            self.counts.unwarmed_prior_starts += 1;
        }
    }

    /// How much longer the GPU-end plan leads an unwarmed frame than a
    /// warmed one now, ns, off the after-idle edge (no write).
    fn unwarmed_excess_ns(&self) -> u64 {
        let (warm, _) = self.lead_of(false);
        let unwarmed = self.unwarmed_prediction().map_or(warm, |gpu| {
            let scheduled = self.reserve.scheduled(Some(gpu), false, self.fixed_lead_ns);
            self.lead_from(scheduled, false).0
        });
        unwarmed.saturating_sub(warm).max(0).unsigned_abs()
    }

    /// `plan` led at the unwarmed frames' G-time
    /// ([`Self::unwarmed_prediction`]) on its own target: its start and call
    /// sooner by that lead's excess over its own, its G-time planned as the
    /// prediction (F-841). It is kept as it is, marked led, when it is led
    /// so already, led for a measurement (a rise check's frame at the
    /// ceiling, a recheck's deep), led as long already (a frame after
    /// idle's start lead, the ceiling), or there is no prediction yet. No
    /// write. Out of line: a warmed frame never comes here.
    #[cold]
    #[inline(never)]
    fn led_unwarmed(&self, plan: Plan, work_ns: u64) -> Plan {
        if plan.led_unwarmed || plan.lead.measure.is_some() {
            return plan;
        }
        let Some(gpu) = self.unwarmed_prediction() else {
            return plan;
        };
        let cold = plan.after_idle && self.plan_kind != PacePlan::Call;
        let scheduled = self.reserve.scheduled(Some(gpu), cold, self.fixed_lead_ns);
        let (m, lead) = self.lead_from(scheduled, cold);
        if m <= plan.reserve_ns {
            return Plan {
                lead: Lead {
                    gpu_predicted_ns: Some(gpu.predicted_ns),
                    ..plan.lead
                },
                led_unwarmed: true,
                ..plan
            };
        }
        // A plan held for its key (one since left, say) stays held; one held
        // at the call minimum is led off it.
        let kept_held = plan.lead.held && !plan.lead.held_at_minimum;
        let call_ns = add_signed(plan.target_ns, -m);
        Plan {
            start_ns: call_ns.saturating_sub(work_ns),
            call_ns,
            reserve_ns: m,
            // One planned on a path since left stays that path's: the lead
            // is longer, what its landing tells is not.
            lead: Lead {
                gpu_predicted_ns: Some(gpu.predicted_ns),
                held: lead.held || kept_held,
                held_at_minimum: lead.held_at_minimum && !kept_held,
                left_path: plan.lead.left_path,
                ..lead
            },
            led_unwarmed: true,
            ..plan
        }
    }

    /// Marks `lead` ([`Lead::unwarmed_gap`]) when the frame on `target_ns`,
    /// planned again for an unwarmed lead (`repeated`) or right after one,
    /// follows a target left empty (F-841): one planned again always does; the
    /// frame right after does when it leaves one empty too, whatever left it
    /// (the repeat's longer lead or late call, in the window run's misses).
    /// Only a repeat's next frame: a stream slower than the display whose
    /// frames are unwarmed is read as a warm one is (rule 4), bar its repeats.
    /// A frame planned again also drained the targets it left empty, as a frame
    /// its acquire moved does (rule 7), of the queue behind a late reading
    /// still to come of a frame planned before it, which then skips only past
    /// the rest. It adds to a move's count still waiting for that reading
    /// (F-858): a repeat is no miss, so no reading of its own asks for those
    /// targets, and both drained the same queue. Before, such a reading's
    /// skip left one more target empty after the repeat had drained the
    /// queue, and the frame after it, behind a frame on time, could land
    /// shallow on the DELL, with only a skip's guard run. Out of line, and
    /// the mark set here: only a repeat and its next frame come here, and a
    /// steady start carries no value across.
    #[cold]
    #[inline(never)]
    fn unwarmed_gap(&mut self, lead: &mut Lead, target_ns: u64, repeated: bool) {
        self.after_repeat = repeated;
        let period = self.grid.period_ns();
        let empty = match self.last_target_ns.filter(|_| period > 0) {
            Some(last) => {
                ((target_ns.saturating_sub(last) + period / 2) / period).saturating_sub(1)
            }
            None => 0,
        };
        if repeated && empty > 0 {
            // A move or repeat still waiting keeps its target as its part's
            // boundary (one older than it merges in: three within a
            // reading's lag).
            self.moved_waiting = self.moved;
            let waiting = self.moved.map_or(0, |(_, stepped)| stepped);
            self.moved = Some((target_ns, waiting.saturating_add(empty)));
        }
        lead.unwarmed_gap = repeated || empty > 0;
    }

    /// `plan`, for the frame after an unwarmed one (F-841): led as
    /// [`Self::led_unwarmed`] leads an unwarmed frame when its start, so
    /// moved, has not passed, so a run of unwarmed frames is planned again
    /// once, at its first; else as it is, to be judged at its start, and as
    /// it is while the pre-warm is off. No write. Out of line: a warmed
    /// stream never comes here.
    #[cold]
    #[inline(never)]
    fn led_after_unwarmed(&self, plan: Plan, now_ns: u64, work_ns: u64) -> Plan {
        // The pre-warm off since: this frame sleeps, told warm, on the
        // warmed prediction moved to the unwarmed one (F-856).
        if !self.prewarm(now_ns) {
            return plan;
        }
        let led = self.led_unwarmed(plan, work_ns);
        if now_ns <= led.start_ns { led } else { plan }
    }

    /// The G-time an unwarmed frame is planned with (F-841): the warmed
    /// prediction plus the unwarmed frames' predicted excess over it once
    /// [`crate::GPU_KNOWN_MIN`] of them are known, else plus
    /// [`UNWARMED_GPU_PRIOR`]. The warmed prediction alone once twice
    /// [`GPU_TIMES`] unwarmed G-times came in a row: the warmed ring then
    /// holds only theirs, and the excess would count a step twice. `None`
    /// with no warmed prediction: the frame is planned at its key's start,
    /// as any.
    fn unwarmed_prediction(&self) -> Option<GpuPrediction> {
        let warm = self.gpu_predicted?;
        if self.unwarmed_run as usize >= 2 * GPU_TIMES {
            return Some(warm);
        }
        let (excess_ns, median_ns) = self
            .gpu_unwarmed_predicted
            .map_or((UNWARMED_GPU_PRIOR_NS, UNWARMED_GPU_PRIOR_NS), |own| {
                (own.predicted_ns, own.recent_median_ns)
            });
        Some(GpuPrediction {
            predicted_ns: warm.predicted_ns.saturating_add(excess_ns),
            recent_median_ns: warm.recent_median_ns.saturating_add(median_ns),
        })
    }

    /// [`Self::plain_plan`]'s skip and ceiling, for `plan` (`checking`: a
    /// rise check is due), and a recheck's deep lead
    /// ([`Self::recheck_led`]), solved as [`Self::present_plan_of`] solves
    /// them (F-508). Solved again at every decide, it gives a held plan the same
    /// answer while the grid's phase moves less than half a refresh between
    /// decides, so the plan moves once: the count rounds at T/2, so after a
    /// half-refresh re-anchor a held plan can take one refresh more or less
    /// ([`Self::need`]). Out of line: a steady frame has neither.
    #[inline(never)]
    fn plain_moved(&mut self, mut plan: Plan, now_ns: u64, work_ns: u64, checking: bool) -> Plan {
        if !plan.after_idle && self.skip_due > 0 {
            // A reading above the floor, or a probe: the frame aims at
            // least that many refreshes past the next target after the
            // newest started frame's, so the queue drains; the refreshes
            // its own target leaves empty count as skipped. Counted to the
            // nearest refresh, and moved by whole ones: a held plan's
            // target was found on the grid as it stood then, and readings
            // move its phase by microseconds. An exact half keeps the plan.
            let period = self.grid.period_ns().max(1);
            let next = self.last_target_ns.map_or(plan.target_ns, |last| {
                self.grid.target_for(last + period / 2 + 1)
            });
            let empty = (plan.target_ns + period / 2).saturating_sub(next) / period;
            let moved = self.skip_due.saturating_sub(empty);
            if moved > 0 {
                let shift = moved.saturating_mul(period);
                plan.target_ns += shift;
                plan.start_ns += shift;
                plan.call_ns += shift;
                plan.skip_moved = plan
                    .skip_moved
                    .saturating_add(u8::try_from(moved).unwrap_or(u8::MAX));
                if self.after_idle(plan.target_ns) {
                    plan = self.led_after_idle(plan, work_ns);
                }
            }
        }
        // The rise check's frame is called at the ceiling, on the target
        // its skip gave it. Once: a plan already at the ceiling waits for
        // its start, and a late wake plans it again. Not after idle, which
        // drops the check; nor when the ceiling's call, no longer on time,
        // would move the frame past the edge, where the move would cost a
        // refresh and drop the check: the frame keeps its own target and
        // lead, and its start leaves the check to the next frame, once.
        if checking && !plan.after_idle && !plan.lead.is_check() {
            let checked = self.at_ceiling(plan, now_ns, work_ns);
            if self.after_idle(checked.target_ns) {
                plan.leaves_check = true;
            } else {
                // A held plan that left the check at an earlier decide (a
                // longer work estimate made its ceiling late) is the
                // check's frame once its ceiling is on time.
                plan = Plan {
                    leaves_check: false,
                    ..checked
                };
            }
        } else if !checking && plan.lead.is_check() {
            // Its check was dropped while it waited (a floor change, a new
            // plan or path): led again, on its target.
            plan = self.off_ceiling(plan, work_ns);
        }
        // A recheck's frames are led deep (F-780 (d)): its skip's, and the
        // two after it. Once, as the check's: a plan already led so waits
        // for its start. Not a check's frame, called at the ceiling anyway
        // and read for its check; nor after idle, which drops the recheck.
        // One the recheck no longer wants (its verdict came, or it was
        // dropped while the plan waited) is led again, on its target.
        if self.rechecking(&plan) {
            if plan.lead.measure.is_none() {
                plan = self.recheck_led(plan, now_ns, work_ns);
            }
        } else if plan.lead.is_recheck() {
            plan = self.off_ceiling(plan, work_ns);
        } else if self.keep_alive_e.is_some() || plan.lead.is_keep_alive() {
            // A full-screen lowering to 0 is kept alive by a skip's frame
            // led deep (F-1078), once, as a recheck's.
            plan = self.kept_alive(plan, now_ns, work_ns);
        }
        plan
    }

    /// Whether `plan` is one of a recheck's frames (F-780 (d)): its skip's,
    /// due, or one of the two after it; never after idle.
    fn rechecking(&self, plan: &Plan) -> bool {
        !plan.after_idle
            && (self.recheck_frames > 0
                || (self.skip_due > 0 && self.probe_due == Some(ProbeKind::Recheck)))
    }

    /// `plan`, moved past the after-idle edge by its skip, led there as
    /// [`Self::plan_at`] leads a frame after idle, as
    /// [`Self::present_plan_of`] leads a present deadline's (F-508).
    fn led_after_idle(&self, plan: Plan, work_ns: u64) -> Plan {
        Plan {
            replanned: plan.replanned,
            skip_moved: plan.skip_moved,
            ..self.plan_led(plan.target_ns, work_ns, true)
        }
    }

    /// What a frame takes when it starts (rule 4): a skip due is spent,
    /// dropped as after idle when the frame comes after idle (no queue is
    /// left for it or a probe to drain, nor for a probe to find: the probe
    /// due counts as run), and readings are judged again from the frame
    /// on; the frames before it are still read as queued. A rise check due
    /// is dropped after idle: such a frame says nothing of the path a
    /// stream takes. One the frame's plan leaves ([`Plan::leaves_check`])
    /// waits for the next frame, once: left a second time, it is dropped,
    /// so a stale check never stays due. Taken at the start, not when the
    /// frame is planned, so a plain plan dropped for a present deadline or
    /// planned again leaves them due (F-509), as a present deadline's wait
    /// does.
    #[inline]
    fn take_due(&mut self, plan: &Plan) {
        if self.skip_due > 0 || self.check.is_some() || self.recheck_frames > 0 {
            self.take_due_now(plan);
        }
    }

    /// [`Self::take_due`]'s writes. Out of line: a steady frame has none.
    #[inline(never)]
    fn take_due_now(&mut self, plan: &Plan) {
        // One of a recheck's frames starts; after idle, none is left: the
        // recheck is dropped (F-780 (d)).
        if self.recheck_frames > 0 {
            self.recheck_frames = if plan.after_idle {
                0
            } else {
                self.recheck_frames - 1
            };
        }
        if self.skip_due > 0 {
            if plan.lead.is_keep_alive() {
                self.take_keep_alive();
            }
            self.spend_skip(plan.target_ns, plan.after_idle, false);
        }
        if let Some(check) = self.check.filter(|check| !check.planned) {
            if plan.after_idle || (plan.leaves_check && check.left) {
                self.check = None;
                #[cfg(feature = "metrics")]
                {
                    self.counts.rise_checks_dropped += 1;
                }
            } else if plan.leaves_check {
                self.check = Some(RiseCheck {
                    left: true,
                    ..check
                });
            }
        }
    }

    /// The skip due, spent by the frame aimed at `target_ns` as it starts
    /// ([`Self::take_due`]) or as its acquire moves it ([`Self::on_acquired`]):
    /// readings are judged again from that frame on. Applied, a probe does
    /// its part ([`ProbeKind`]): a ladder probe doubles the ladder's gap and
    /// marks the floor probed, the confirming probe is done, a recheck runs
    /// (its verdict is the readings'), its frame and the two after it led
    /// deep (F-780 (d)). Dropped on a frame `after_idle`, the skip is
    /// counted with those dropped after idle and a probe tests nothing, but
    /// a ladder probe still marks the floor probed (no queue stood in front
    /// of that frame, rule 4). Spent by a frame its acquire `moved` (rule
    /// 7), started before the recheck came due and not led deep, a recheck
    /// is inconclusive: armed again.
    fn spend_skip(&mut self, target_ns: u64, after_idle: bool, moved: bool) {
        let probe = self.probe_due.take();
        if after_idle {
            self.counts.dropped_after_idle += self.skip_due;
            self.floor_probed |= probe == Some(ProbeKind::Ladder);
        } else {
            match probe {
                Some(ProbeKind::Ladder) => {
                    self.probe_gap_ns = (self.probe_gap_ns * 2).min(LADDER_DONE_GAP_NS);
                    self.floor_probed = true;
                }
                Some(ProbeKind::Confirm) => self.confirm_at = None,
                Some(ProbeKind::Recheck) if moved => self.recheck_read(false),
                Some(ProbeKind::Recheck) => {
                    self.recheck = self.recheck.map(|recheck| Recheck::Running {
                        tries: recheck.tries(),
                        once: recheck.once(),
                        fast: recheck.fast(),
                    });
                    self.recheck_frames = 2;
                }
                Some(ProbeKind::Startup) | None => {}
            }
        }
        self.skip_due = 0;
        self.judge_from = Some(target_ns);
    }

    /// `plan` as the rise check's frame (rule 4): called at the reserve's
    /// ceiling and held, on its target, or on the next one when its build
    /// could no longer make that call.
    fn at_ceiling(&self, mut plan: Plan, now_ns: u64, work_ns: u64) -> Plan {
        let Some(ceiling) = self.reserve.ceiling_ns() else {
            return plan;
        };
        let tolerance = (work_ns / 2).max(PACE_MAX_SPIN_NS);
        let mut call_ns = add_signed(plan.target_ns, -ceiling);
        if now_ns > call_ns.saturating_sub(work_ns).saturating_add(tolerance) {
            let period = self.grid.period_ns();
            plan.target_ns += period;
            call_ns += period;
        }
        plan.call_ns = call_ns;
        plan.start_ns = call_ns.saturating_sub(work_ns);
        plan.reserve_ns = ceiling;
        plan.lead.held = true;
        plan.lead.held_at_minimum = false;
        plan.lead.measure = Some(Measure::Check);
        plan.moved_back = 0;
        plan
    }

    /// `plan` as one of a recheck's frames (F-780 option (d)): called with
    /// the most lead its decide at `now_ns` can still make on its own
    /// target, up to the reserve's ceiling, and held. Never on a later
    /// target: one whose ceiling start has passed (heavy work, a late
    /// decide) keeps its target, called `work_ns` after the decide, where
    /// [`Self::at_ceiling`] would move it a refresh on and cost a repeat;
    /// one that cannot make even its own lead keeps it. Solved again at
    /// each decide of a present deadline's frame, it gives the same start
    /// as the wait passes: the lead shrinks with the room only once the
    /// room is under the ceiling, when the start is now. At a full-screen
    /// lowest of 1 the lead goes no deeper than a direct path needs
    /// ([`Self::direct_lead_ns`], F-1078): deeper, a composited path one
    /// refresh deep lands its frames at 0 too, and the lowering its frames
    /// read undoes itself at the frames' own lead. With no G-hat yet that
    /// lead is unknown, and the recheck is led to the ceiling as before
    /// F-1078.
    fn recheck_led(&self, plan: Plan, now_ns: u64, work_ns: u64) -> Plan {
        let cap = if self.path.full_screen && self.base == Some(1) {
            self.direct_lead_ns()
        } else {
            None
        };
        self.led_deep(plan, now_ns, work_ns, cap, Measure::Recheck)
    }

    /// `plan` led deep for `measure`, as [`Self::recheck_led`] leads a
    /// recheck's frame: the most lead its decide at `now_ns` can still make
    /// on its own target, up to the reserve's ceiling and `cap`, never
    /// under its own, and held.
    fn led_deep(
        &self,
        mut plan: Plan,
        now_ns: u64,
        work_ns: u64,
        cap: Option<i64>,
        measure: Measure,
    ) -> Plan {
        let Some(ceiling) = self.reserve.ceiling_ns() else {
            return plan;
        };
        let room = plan
            .target_ns
            .saturating_sub(now_ns.saturating_add(work_ns));
        let lead = ceiling
            .min(cap.unwrap_or(i64::MAX))
            .min(i64::try_from(room).unwrap_or(i64::MAX))
            .max(plan.reserve_ns);
        plan.call_ns = add_signed(plan.target_ns, -lead);
        plan.start_ns = plan.call_ns.saturating_sub(work_ns);
        plan.reserve_ns = lead;
        plan.lead.held = true;
        plan.lead.held_at_minimum = false;
        plan.lead.measure = Some(measure);
        plan.moved_back = 0;
        plan
    }

    /// The lead a frame needs to land at 0 on a direct full-screen path:
    /// G-hat and a third of the refresh the grid measured (F-1078). On the
    /// panel's 2026-12-16 window, frames at floor 0 landed at 0 99.3 % of
    /// the time with a GPU end 2.5-2.75 ms before their target on direct
    /// paths (27 runs), and none under 3.0 ms on the composited paths one
    /// refresh deep (B-04, B-36): a third of 8.33 ms, 2.78 ms, parts them.
    /// The refresh is the display's as measured, not a constant per
    /// display. `None` with no G-hat.
    fn direct_lead_ns(&self) -> Option<i64> {
        let predicted = self.gpu_prediction()?;
        i64::try_from(predicted.saturating_add(self.grid.period_ns() / 3)).ok()
    }

    /// Whether `plan`, decided at `now_ns`, is a full-screen lowering to 0's
    /// keep-alive (F-1078). C4's recheck lowers a full-screen lowest of 1
    /// to 0 on frames led deep, and E then climbs, a step for each two
    /// misses, to where the path's frames land at 0 at their own lead. A
    /// lowering made with E low climbs for over a second, and the floor
    /// window ages its newest depth-0 reading out after [`FLOOR_SPAN`]:
    /// in the 2026-12-16 window the floor went back to 1 about 0.2 s before
    /// the climb would have held it (B-08, B-28), and climbed again there.
    /// So while the lowering waits for its confirmation and its newest
    /// depth-0 reading is half a [`FLOOR_SPAN`] old, the frame planned for
    /// a skip is led deep ([`Self::led_deep`]), at the lead a direct path
    /// needs ([`Self::direct_lead_ns`]): read by no reserve, its landing at
    /// 0 renews the window; a deeper one renews nothing and refutes nothing
    /// (a rise, a restore and the window's age still do), and the next
    /// skip's frame tries again. Only while E climbs: a keep-alive is led
    /// only once E stands [`crate::PACED_MARGIN_STEP_UP`] or more above
    /// where it stood at the lowering or the last keep-alive, and only
    /// while the frame's own lead (its plan's, before a keep-alive led it)
    /// is under the keep-alive's. Frames late at their own lead with E
    /// standing still are not a climb (the window's A-full-03 and A-full-42
    /// held floor 0 for 7 s that way, a refresh missed every third): the
    /// window ages out and the floor rises. The bound: a keep-alive needs a
    /// step of E, and none is led once the frame's own lead reaches the
    /// keep-alive's, E at a third of the refresh (on the call plan with no
    /// fixed lead, m at G-hat and a third of the refresh). So a lowering
    /// takes at most (T/3 - E at the lowering) / step keep-alives (on the
    /// call plan, (G-hat + T/3 - m at the lowering) / step, with G-hat as
    /// it stands), each renewing the
    /// window for up to [`FLOOR_SPAN`]; while E creeps with most misses not
    /// its own, about one refresh in three is repeated meanwhile (about 38
    /// keep-alives on the 120 Hz panel from E at -1.0 ms). The hold ends
    /// when E reaches the path's need, which is under the keep-alive's lead
    /// whenever the keep-alive lands at 0, or stops stepping. No count cap
    /// (tried and dropped, F-1078 round 2: E climbs only at floor 0, so a
    /// cap split the climb, and the Sim's creeps repeated 15-20 % more
    /// refreshes and confirmed about twice as late). The cheap tests
    /// first, the window's ring scan last. Out of line: a present
    /// deadline's solve reaches it only while a lowering is armed.
    #[inline(never)]
    fn keep_alive_due(&self, plan: &Plan, now_ns: u64) -> bool {
        let Some(e_last) = self.keep_alive_e else {
            return false;
        };
        if self.skip_due == 0
            || plan.after_idle
            || !matches!(plan.lead.measure, None | Some(Measure::KeepAlive))
            || !self.path.full_screen
            || self.fixed_lead_ns.is_some()
            || self.lowered_from.is_none()
            || self.base != Some(0)
            || self.window.floor() != Some(0)
        {
            return false;
        }
        let (Some(e), Some(direct), Some(ceiling)) = (
            self.reserve.reserve_ns(),
            self.direct_lead_ns(),
            self.reserve.ceiling_ns(),
        ) else {
            return false;
        };
        let step = crate::PACED_MARGIN_STEP_UP.as_nanos() as i64;
        // A keep-alive's plan, held across decides, was led from its own
        // lead, which was under the keep-alive's then.
        if e < e_last.saturating_add(step)
            || (!plan.lead.is_keep_alive() && plan.reserve_ns >= direct.min(ceiling))
        {
            return false;
        }
        self.window
            .newest_at_most(0)
            .is_some_and(|newest| now_ns.saturating_sub(newest) >= KEEP_ALIVE_AGE_NS)
    }

    /// `plan` as a lowering's keep-alive ([`Self::keep_alive_due`]): led deep
    /// to the lead a direct path needs. `None` if its decide comes too late
    /// for that lead (a keep-alive comes due while a frame planned at its
    /// own lead waits for its start, the depth-0 reading's age or E's step
    /// reached then): led only as deep as its room, it would land as a
    /// plain frame does, yet be read as a keep-alive, by no reserve, and
    /// take the step the next one waits for. The frame stays as planned,
    /// and the next skip's frame tries again. `slack_ns` is a present
    /// deadline's tolerance ([`Self::present_plan_of`]): any solve on one,
    /// its wake or one made while it waits (on input, a display or rate
    /// move), up to that late for the keep-alive's start, is still one
    /// while its own start is still ahead, led at its room: as shallow as
    /// the lead less the tolerance, and always above its own lead (round-3
    /// council reviews). Such a shallow one may land as a plain frame does
    /// and take the step; it is counted deep if it lands deep. One solved
    /// at or after its own start is none: its room is its own lead or less,
    /// under the keep-alive's, and it stays as planned. (Was, round 2: its
    /// own lead more than the slack under the keep-alive's, which ended a
    /// present deadline's keep-alives with E a third of the refresh less
    /// the tolerance; both round-2 council reviews.) With no slack, the
    /// start is ahead whenever there is room, [`Self::keep_alive_due`]
    /// keeping the frame's own lead under the keep-alive's; but a held plan
    /// keeps the start its first work estimate set, while the room is taken
    /// on the decide's, so a frame whose estimate shrank by more than the
    /// two leads' gap past its start stays as planned (round 2 led it).
    fn keep_alive_led(&self, plan: Plan, now_ns: u64, work_ns: u64, slack_ns: u64) -> Option<Plan> {
        let lead = self.direct_lead_ns()?.min(self.reserve.ceiling_ns()?);
        let room = plan
            .target_ns
            .saturating_sub(now_ns.saturating_add(work_ns))
            .saturating_add(slack_ns);
        (i64::try_from(room).unwrap_or(i64::MAX) >= lead && plan.start_ns > now_ns)
            .then(|| self.led_deep(plan, now_ns, work_ns, Some(lead), Measure::KeepAlive))
    }

    /// `plan` led as a keep-alive if it is one ([`Self::keep_alive_due`]),
    /// once, as a recheck's frame: a plan already led so waits for its
    /// start; one no longer wanted is led again, on its target. Out of line:
    /// a steady frame plans none.
    #[cold]
    #[inline(never)]
    fn kept_alive(&mut self, plan: Plan, now_ns: u64, work_ns: u64) -> Plan {
        match (
            self.keep_alive_due(&plan, now_ns),
            plan.lead.is_keep_alive(),
        ) {
            (true, false) if plan.lead.measure.is_none() => self
                .keep_alive_led(plan, now_ns, work_ns, 0)
                .unwrap_or(plan),
            (false, true) => self.off_ceiling(plan, work_ns),
            _ => plan,
        }
    }

    /// A keep-alive starts: counted, and E taken as it stands, for the next
    /// to find it a step higher ([`Self::keep_alive_due`]). Out of line: a
    /// steady frame is none.
    #[cold]
    #[inline(never)]
    fn take_keep_alive(&mut self) {
        self.counts.keep_alives += 1;
        self.keep_alive_e = self.reserve.reserve_ns();
    }

    /// A keep-alive's reading, `late` refreshes past its target, against
    /// the `floor` its own reading left (F-1078): at 0 it renewed the floor
    /// window, and judges nothing more; deeper, it is counted deep whatever
    /// that floor (its own reading may have aged the window out, the floor
    /// rising to meet it), drains what lies past the floor as any late
    /// frame, so the frames queued behind it are not blamed, and starts no
    /// rise, proves or drops no suspect and counts against no lowering's
    /// confirmation. Out of line: a steady frame is none.
    #[cold]
    #[inline(never)]
    fn keep_alive_read(&mut self, late: i64, floor: i64) {
        if late > 0 {
            self.counts.keep_alive_deep += 1;
        }
        if late > floor {
            self.drain(late - floor);
        }
    }

    /// `plan`, made at the ceiling for a check that was dropped before it
    /// started, or led deep for a recheck whose verdict came or that was
    /// dropped before it started (F-780 (d)), or for a keep-alive no longer
    /// due (F-1078), led again as [`Self::plan_at`] leads a frame, on its
    /// target.
    fn off_ceiling(&mut self, mut plan: Plan, work_ns: u64) -> Plan {
        let (m, lead) = self.lead(plan.after_idle && self.plan_kind != PacePlan::Call);
        plan.call_ns = add_signed(plan.target_ns, -m);
        plan.start_ns = plan.call_ns.saturating_sub(work_ns);
        plan.reserve_ns = m;
        plan.lead = lead;
        plan.led_unwarmed = false;
        plan
    }

    /// How the rise check's frame `frame`, or a recheck's, read `late`
    /// against `floor`, landed, judged by the pacer as the reserve judges
    /// its own frames:
    /// on time, a cost miss (its call came back past the slack), a GPU miss
    /// on the GPU-end plan (its G-time unknown at its reading, or over the
    /// prediction by more than [`GPU_MISS_EXCESS`]), a stretch, or the
    /// display's.
    fn check_landing(&self, frame: &Unread, late: i64, floor: i64) -> Landing {
        if late <= floor {
            return Landing::Clean;
        }
        let deadline_ns = add_signed(frame.target_ns, -frame.reserve_ns);
        if frame.returned_ns > deadline_ns.saturating_add(PACED_CALL_SLACK_NS) {
            return Landing::CostMiss;
        }
        if self.plan_kind == PacePlan::GpuEnd {
            let predicted_ns = frame.lead.gpu_predicted_ns.unwrap_or(0);
            if frame
                .gpu_ns
                .is_none_or(|gpu| gpu > predicted_ns.saturating_add(GPU_MISS_EXCESS_NS))
            {
                return Landing::GpuMiss;
            }
        }
        if late - floor >= 2 {
            Landing::Stretch
        } else {
            Landing::CompositorMiss
        }
    }

    /// The check of a floor rise to `level` read on `frame` against
    /// `floor` (rule 4), or `None` when the rise needs none: the frame was
    /// called at the ceiling, as the first floor is read, or a measurement
    /// arm holds the lead, which no step would move.
    fn check_of(&self, frame: &Unread, level: i64, floor: i64) -> Option<RiseCheck> {
        if self.fixed_lead_ns.is_some() || frame.reserve_ns >= self.reserve.ceiling_ns()? {
            return None;
        }
        let step_from_ns = if self.plan_kind == PacePlan::GpuEnd {
            frame
                .lead
                .margin_ns
                .filter(|_| !frame.lead.held || frame.lead.held_at_minimum)
        } else {
            Some(frame.reserve_ns)
        };
        Some(RiseCheck {
            level,
            step_from_ns,
            floor,
            planned: false,
            left: false,
        })
    }

    /// The plan of a frame deciding at `now_ns`: the first refresh of the
    /// grid at or after `now + work + m`, and more than half a period after
    /// the previous target (`target_k + T` on the grid as it stands). m is
    /// the plan's call lead (rule 5); a frame planned after idle is planned
    /// again cold: at the GPU-end plan's start, or its warm lead when that
    /// is longer (F-508), and at the one-sided plan's m, without its G-time
    /// rise.
    #[inline]
    fn plan_at(&mut self, now_ns: u64, work_ns: u64) -> Plan {
        let plan = self.plan_with(now_ns, work_ns, false);
        if plan.after_idle && self.plan_kind != PacePlan::Call {
            return self.plan_cold(now_ns, work_ns, plan);
        }
        plan
    }

    /// [`Self::plan_at`] for a frame after idle, `warm` its warm plan. Out
    /// of line: a steady frame never comes here, and its plan stays small.
    #[inline(never)]
    fn plan_cold(&mut self, now_ns: u64, work_ns: u64, warm: Plan) -> Plan {
        let cold = self.plan_with(now_ns, work_ns, true);
        self.cold_after_idle(warm, cold, work_ns)
    }

    /// The plan of a frame after idle, given its warm plan `warm` (after
    /// idle) and its cold one: the cold plan, unless its shorter lead
    /// reaches back across the after-idle edge, onto a target a warm-led
    /// frame cannot make and whose queue is not empty; then the warm
    /// plan's target (the first after idle the frame can make), led cold.
    /// Only the one-sided plan's cold lead can be the shorter: the GPU-end
    /// plan's is never shorter than its warm one (F-508).
    fn cold_after_idle(&self, warm: Plan, cold: Plan, work_ns: u64) -> Plan {
        if cold.after_idle {
            cold
        } else {
            self.plan_on(
                warm.target_ns,
                work_ns,
                cold.reserve_ns,
                cold.lead,
                warm.after_idle,
            )
        }
    }

    /// [`Self::plan_at`] with the lead planned warm or `cold`.
    #[inline]
    fn plan_with(&mut self, now_ns: u64, work_ns: u64, cold: bool) -> Plan {
        let (m, lead) = self.lead(cold);
        let need = self.need(now_ns, work_ns, m);
        let target_ns = self.grid.at_or_after(need);
        self.plan_on(target_ns, work_ns, m, lead, self.after_idle(target_ns))
    }

    /// [`Self::plan_at`] with no write: what it would plan at `now_ns`.
    #[cfg(test)]
    fn plan_at_of(&self, now_ns: u64, work_ns: u64) -> Plan {
        self.plan_at_past(now_ns, work_ns, self.idle_edge())
    }

    /// [`Self::plan_at`] with no write, `edge` being the after-idle edge
    /// ([`Self::idle_edge`]) the solve that asks found once.
    fn plan_at_past(&self, now_ns: u64, work_ns: u64, edge: Option<u64>) -> Plan {
        let plan = self.plan_of(now_ns, work_ns, false, edge);
        if plan.after_idle && self.plan_kind != PacePlan::Call {
            let cold = self.plan_of(now_ns, work_ns, true, edge);
            return self.cold_after_idle(plan, cold, work_ns);
        }
        plan
    }

    /// [`Self::plan_with`] with no write, against the after-idle edge
    /// `edge`.
    fn plan_of(&self, now_ns: u64, work_ns: u64, cold: bool, edge: Option<u64>) -> Plan {
        let (m, lead) = self.lead_of(cold);
        let target_ns = self.grid.target_for(self.need(now_ns, work_ns, m));
        self.plan_on(target_ns, work_ns, m, lead, past_edge(edge, target_ns))
    }

    /// When a frame deciding at `now_ns` with a lead of `m` can reach the
    /// glass: `now + work + m`, and more than half a period after the
    /// previous target. The half counts from that target, not from the
    /// grid: when the grid's anchor sits half a refresh off it (the adaptive
    /// panel's half-refresh steps, a display change), the next target flips
    /// a whole refresh on a nanosecond, and a skip of one then drains to
    /// last + 3T/2 or to last + 5T/2, the second past the floor-0 edge:
    /// after idle, its skip dropped. At most once a rest; step 2's trace
    /// logs the anchor's phase against the previous target to rule on it
    /// (F-508 council Q2).
    fn need(&self, now_ns: u64, work_ns: u64, m: i64) -> u64 {
        let need = add_signed(now_ns.saturating_add(work_ns), m);
        self.last_target_ns
            .map_or(need, |last| need.max(last + self.grid.period_ns() / 2 + 1))
    }

    /// The plan of a frame aimed at `target_ns` and called `m` (planned as
    /// `lead`) before it, `after_idle` whether that target comes after idle
    /// ([`Self::after_idle`]; a solve that found the edge once passes its
    /// answer).
    fn plan_on(&self, target_ns: u64, work_ns: u64, m: i64, lead: Lead, after_idle: bool) -> Plan {
        let call_ns = add_signed(target_ns, -m);
        Plan {
            target_ns,
            start_ns: call_ns.saturating_sub(work_ns),
            call_ns,
            reserve_ns: m,
            on_grid: self.grid.anchor_ns().is_some(),
            after_idle,
            lead,
            replanned: false,
            leaves_check: false,
            skip_moved: 0,
            moved_back: 0,
            led_unwarmed: false,
        }
    }

    /// The plan of the frame a present deadline `present_ns` wants (F-446),
    /// deciding at `now_ns`, with no write: the first target whose glass
    /// ([`GlassClock::solve`]) is at or after the deadline, among those whose
    /// start is still on time (no more than the start's tolerance past
    /// `now_ns`, rule 1), led as [`Self::plan_at`] leads a frame on it
    /// (cold after idle). A skip due aims it at least that many refreshes
    /// past the next target after the newest started frame's (the
    /// refreshes its own target leaves empty count as skipped), and a
    /// rise check due calls it at the ceiling (on the next target when
    /// that call is no longer on time), and a recheck's frame is led deep
    /// ([`Self::recheck_led`]). All are taken here, so the frame
    /// is led as the target it lands on: one a skip moves past the
    /// after-idle edge is led as after idle, which drops the skip (rule 4);
    /// a ceiling that would move it past the edge is not taken, and the
    /// frame's start leaves the check to the next frame, once
    /// ([`Plan::leaves_check`]).
    ///
    /// Returns it with the refreshes it leaves empty after the newest
    /// started frame's target (the first target after it counts none):
    /// counted from that target, not from `now_ns`, they stay the same as
    /// the wait passes, so the start a wait parks on is the one it wakes
    /// to. Before a grid anchor (a new display, before its first frame)
    /// too: [`Self::present_target`] then takes targets through the
    /// deadline's own, not the clock's.
    ///
    /// The tolerance applies to a first solve as to a wake: a deadline
    /// first asked for up to the tolerance past a target's start takes
    /// that target and starts at once, as a late wake keeps its own.
    ///
    /// O(1): at most drawables + floor targets up to the after-idle edge,
    /// then the candidate from the offset wanted and a step either way.
    /// The edge is found once a solve, and every target is classed against
    /// it; each lead the reserve gives, warm and cold, is asked once a
    /// solve at most (the reserve's cold ask still plans the warm lead
    /// inside it, F-508 council C-2).
    fn present_plan_of(&self, now_ns: u64, work_ns: u64, present_ns: u64) -> (Plan, u64) {
        let tolerance = (work_ns / 2).max(PACE_MAX_SPIN_NS);
        let edge = self.idle_edge();
        let first = self.plan_at_past(now_ns.saturating_sub(tolerance), work_ns, edge);
        let period = self.grid.period_ns().max(1);
        let next = self.last_target_ns.map_or(first.target_ns, |last| {
            self.grid.target_for(last + period / 2 + 1)
        });
        let mut target_ns = self.present_target(first.target_ns, present_ns, edge);
        if self.skip_due > 0 && !past_edge(edge, target_ns) {
            let drained = next.saturating_add(self.skip_due.saturating_mul(period));
            if drained > target_ns {
                target_ns = self.present_target(drained, present_ns, edge);
            }
        }
        let waited = target_ns.saturating_sub(next) / period;
        let after_idle = past_edge(edge, target_ns);
        let cold = |after_idle: bool| after_idle && self.plan_kind != PacePlan::Call;
        let mut plan = if target_ns == first.target_ns {
            first
        } else if cold(after_idle) == cold(first.after_idle) {
            // The lead hangs not on the target, only on whether the frame
            // is led cold: led as `first` was, it takes the lead `first`
            // carries, which `plan_led` would ask the reserve for again.
            self.plan_on(target_ns, work_ns, first.reserve_ns, first.lead, after_idle)
        } else {
            self.plan_led(target_ns, work_ns, after_idle)
        };
        if !plan.after_idle && self.check.is_some_and(|check| !check.planned) {
            let checked = self.at_ceiling(plan, now_ns, work_ns);
            if past_edge(edge, checked.target_ns) {
                plan.leaves_check = true;
            } else {
                plan = checked;
            }
        }
        // A recheck's frames are led deep, as a plain frame's
        // ([`Self::plain_moved`]).
        if self.rechecking(&plan) && !plan.lead.is_check() {
            plan = self.recheck_led(plan, now_ns, work_ns);
        } else if self.keep_alive_e.is_some() && self.keep_alive_due(&plan, now_ns) {
            // A lowering's keep-alive too ([`Self::kept_alive`]), a wake up
            // to the tolerance late still one.
            plan = self
                .keep_alive_led(plan, now_ns, work_ns, tolerance)
                .unwrap_or(plan);
        }
        (plan, waited)
    }

    /// The plan of a frame on `target_ns`, led as [`Self::plan_at`] leads
    /// one there (cold `after_idle`, whether the target comes after idle),
    /// with no write.
    fn plan_led(&self, target_ns: u64, work_ns: u64, after_idle: bool) -> Plan {
        let cold = after_idle && self.plan_kind != PacePlan::Call;
        let (m, lead) = self.lead_of(cold);
        self.plan_on(target_ns, work_ns, m, lead, after_idle)
    }

    /// [`Self::present_plan_of`] for a frame that starts: the writes
    /// [`Self::plan_at`] takes first (the reserve's warm schedule: E's
    /// anchor on a key's first warm plan and the recent median; the grid's
    /// provisional anchor), then the plan, which they leave as it was
    /// solved but for a cold plan's margin, read after them as `plan_at`
    /// reads it.
    fn present_plan(&mut self, now_ns: u64, work_ns: u64, present_ns: u64) -> (Plan, u64) {
        let _ = self
            .reserve
            .schedule(self.gpu_predicted, false, self.fixed_lead_ns);
        let solved = self.present_plan_of(now_ns, work_ns, present_ns);
        self.grid.hold_provisional(solved.0.target_ns);
        solved
    }

    /// The first target at or after `first_ns` whose glass is at or after
    /// `present_ns`. Up to the after-idle edge the glass offset slews from
    /// the newest started frame's, so it can stand a refresh or more above
    /// the offset an after-idle frame takes at once, and the glass can go
    /// back across that edge: those targets (at most drawables + floor of
    /// them) are tried in turn. From there on the glass never goes back as
    /// the target moves on.
    ///
    /// Before the grid has a phase (a new display, before its first
    /// frame), `first_ns` is the clock's own time and moves with it: the
    /// targets are then those a period apart through the deadline's own
    /// (the deadline less the offset wanted), which stay put as a wait
    /// passes, so the target a wait parks on is the one it wakes to. A
    /// deadline whose own target is behind `first_ns` takes `first_ns`
    /// itself: nothing is left to wait for.
    ///
    /// `edge` is the after-idle edge the solve found ([`Self::idle_edge`]):
    /// each target's glass asks whether it comes after idle, as `glass_on`
    /// does, against it.
    fn present_target(&self, first_ns: u64, present_ns: u64, edge: Option<u64>) -> u64 {
        let floor = self.window.floor();
        let period = self.grid.period_ns().max(1);
        let reaches = |target_ns: u64| {
            let after_idle = past_edge(edge, target_ns);
            self.glass
                .solve(target_ns, after_idle, floor, self.grid.period_ns())
                .glass_ns
                >= present_ns
        };
        let mut low = first_ns;
        if let Some(edge) = edge {
            while low <= edge {
                if reaches(low) {
                    return low;
                }
                low += period;
            }
        }
        let wanted = self.glass.wanted(floor, period);
        let own = present_ns.saturating_sub(wanted);
        let mut target_ns = if self.grid.anchored() {
            let ahead = own.saturating_sub(low);
            low.saturating_add(ahead.div_ceil(period).saturating_mul(period))
        } else if own >= low {
            // No started frame or floor on this grid: the offset holds, so
            // a target reaches from `own` on, or from the lowest when the
            // glass already stands at the deadline. No walk up to `own`.
            let lowest = own - (own - low) / period * period;
            if reaches(lowest) { lowest } else { own }
        } else {
            // The deadline's own target is behind the first the work can
            // make: that first one, as plain demand starts it, with no wait
            // for the deadline's lattice (F-629: a change that lands inside
            // the new lead builds in its own wake).
            low
        };
        while target_ns >= low.saturating_add(period) && reaches(target_ns - period) {
            target_ns -= period;
        }
        while !reaches(target_ns) {
            target_ns += period;
        }
        target_ns
    }

    /// The glass a frame aimed at `target_ns` would take on the floor
    /// `floor` ([`GlassClock::solve`]): what its start commits.
    /// [`Self::present_target`] solves it with the edge found once.
    #[cfg(test)]
    fn glass_on(&self, target_ns: u64, floor: Option<i64>) -> u64 {
        let after_idle = self.after_idle_on(target_ns, floor);
        self.glass
            .solve(target_ns, after_idle, floor, self.grid.period_ns())
            .glass_ns
    }

    /// When [`Self::decide_for`] starts `plan`, solved for a present
    /// deadline: at its start, never before the started frame's call.
    fn present_start_of(&self, plan: Plan) -> u64 {
        self.pending
            .map_or(plan.start_ns, |pending| plan.start_ns.max(pending.call_ns))
    }

    /// The call lead for the next frame and what it was planned from (rule
    /// 5): the GPU-end plan's m' = E + g_hat from the reserve; the call-lead
    /// plan's m; the one-sided plan's m + max(0, g_hat − g_ref), within the
    /// ceiling, once m is learned and the frame is warm.
    #[inline]
    fn lead(&mut self, cold: bool) -> (i64, Lead) {
        let scheduled = self
            .reserve
            .schedule(self.gpu_predicted, cold, self.fixed_lead_ns);
        self.lead_from(scheduled, cold)
    }

    /// [`Self::lead`] with no write ([`ReserveController::scheduled`]).
    fn lead_of(&self, cold: bool) -> (i64, Lead) {
        let scheduled = self
            .reserve
            .scheduled(self.gpu_predicted, cold, self.fixed_lead_ns);
        self.lead_from(scheduled, cold)
    }

    /// The call lead and its plan from the reserve's `scheduled`. The
    /// one-sided plan's cold frame drops its G-time rise; F-539 removes
    /// that drop.
    #[inline]
    fn lead_from(&self, scheduled: Option<Scheduled>, cold: bool) -> (i64, Lead) {
        let Some(Scheduled {
            lead_ns,
            margin_ns,
            held,
            held_at_minimum,
        }) = scheduled
        else {
            return (0, Lead::default());
        };
        let predicted = self.gpu_prediction();
        let lead = Lead {
            margin_ns,
            gpu_predicted_ns: predicted,
            held,
            held_at_minimum,
            measure: None,
            left_path: false,
            unwarmed: false,
            unwarmed_gap: false,
        };
        if self.plan_kind != PacePlan::OneSided {
            return (lead_ns, lead);
        }
        let rise = match (predicted, self.gpu_ref) {
            (Some(g), Some(base)) if !cold && self.reserve.learned() => {
                i64::try_from(g.saturating_sub(base)).unwrap_or(i64::MAX)
            }
            _ => 0,
        };
        let ceiling = self.reserve.ceiling_ns().unwrap_or(i64::MAX);
        (lead_ns.saturating_add(rise).min(ceiling).max(lead_ns), lead)
    }

    /// Whether a frame aimed at `target_ns` comes after idle: past
    /// [`Self::idle_edge_ns`], more than (drawables + floor) whole
    /// refreshes after the previous target with an eighth of a refresh's
    /// tolerance, so every frame before it has reached the glass (rule 4).
    fn after_idle(&self, target_ns: u64) -> bool {
        self.after_idle_on(target_ns, self.window.floor())
    }

    /// The after-idle edge after the newest started frame's target, on the
    /// floor as it stands ([`Self::idle_edge_ns`]): a target past it comes
    /// after idle ([`Self::after_idle`]). `None` before a frame started on
    /// the grid: none does.
    fn idle_edge(&self) -> Option<u64> {
        let floor = self.window.floor();
        self.last_target_ns
            .map(|last| self.idle_edge_ns(last, floor))
    }

    /// [`Self::after_idle`] on the floor `floor`.
    fn after_idle_on(&self, target_ns: u64, floor: Option<i64>) -> bool {
        self.last_target_ns
            .is_some_and(|last| target_ns > self.idle_edge_ns(last, floor))
    }

    /// The after-idle edge after the target `last` on the floor `floor`:
    /// (drawables + floor) refreshes on, with an eighth of a refresh's
    /// tolerance (F-710). Targets lie on the grid, so a target on the edge's
    /// refresh can sit a little past it for two reasons: the grid
    /// re-anchors on each presented time, whose jitter reaches about 22 us
    /// on the panel's run-2 traces, and after a rest the first reading moves
    /// the grid onto the display's true phase while the previous target
    /// stays on the phase the grid drifted to. An eighth (1.04 ms at
    /// 120 Hz) holds both with room; a drift past it still classes the
    /// edge's frame after idle, once a rest at most. It stays three eighths
    /// short of the adaptive panel's half-refresh steps, which stay after
    /// idle: half a refresh's tolerance would flip those on nanoseconds.
    /// Counted from the previous target, as [`Self::need`]'s half-refresh
    /// guard is, with the flip that guard leaves (F-508 council Q2).
    fn idle_edge_ns(&self, last: u64, floor: Option<i64>) -> u64 {
        last.saturating_add(self.queue_ns(floor))
            .saturating_add(self.grid.period_ns() / 8)
    }

    /// The deepest queue in front of a frame on the floor `floor`: drawables
    /// + floor refreshes.
    fn queue_ns(&self, floor: Option<i64>) -> u64 {
        let drawables = self.display.map_or(1, |display| display.drawables());
        let floor = floor.unwrap_or(0).max(0).unsigned_abs();
        (u64::from(drawables) + floor).saturating_mul(self.grid.period_ns())
    }

    /// The started frame asked for its drawable at `asked_ns` (its build
    /// done) and got it at `acquired_ns` (rule 7). When the drawable was
    /// held (the acquire waited more than [`HELD_DRAWABLE_WAIT`]) and came
    /// more than [`crate::PACED_CALL_SLACK`] after the planned call, the
    /// frame moves to the first target whose call is still ahead of the
    /// acquire (the next one, unless the acquire came later still), or
    /// the skip's whole count of targets past its own when a skip is due
    /// (the refreshes its target leaves empty are not counted, as
    /// [`Self::decide`] counts them), and is called there, unless the
    /// [`MOVES_IN_A_ROW`] frames before it were moved. Returns the moved
    /// plan, which the host holds the call to; `None` when the frame keeps
    /// its plan. Its glass moves with its target, and the next frame's
    /// glass follows on from the moved one (rule 8).
    ///
    /// A frame as late with a free drawable overran its build: it keeps
    /// its plan and is called late (counted in
    /// [`PaceCounts::acquire_overruns`]), since a late call may still make
    /// its latch where a move costs a repeat for certain.
    pub fn on_acquired(&mut self, asked_ns: u64, acquired_ns: u64) -> Option<PaceStart> {
        let period = self.grid.period_ns();
        let pending = self.pending.as_mut().filter(|pending| !pending.called)?;
        if period == 0 {
            return None;
        }
        if acquired_ns <= pending.call_ns.saturating_add(PACED_CALL_SLACK_NS) {
            self.moves_in_row = 0;
            return None;
        }
        if acquired_ns.saturating_sub(asked_ns) <= HELD_DRAWABLE_WAIT_NS {
            // The drawable was free: the frame's own build made it late.
            self.moves_in_row = 0;
            self.counts.acquire_overruns += 1;
            return None;
        }
        if self.moves_in_row >= MOVES_IN_A_ROW {
            self.counts.acquire_kept += 1;
            return None;
        }
        self.moves_in_row += 1;
        // A skip a reading asked for after this frame started is taken
        // here, whole, from the frame's own target: unlike `decide`, the
        // move does not count the refreshes that target leaves empty.
        let due = self.skip_due;
        let targets = ((acquired_ns - pending.call_ns) / period + 1).max(due);
        // This frame's own repeat drained the targets it left empty (F-858):
        // the move adds to its count, not over it, and a part still waiting
        // keeps its boundary. Another frame's is replaced (rule 7).
        let own = self.moved.filter(|&(moved, _)| moved == pending.target_ns);
        if own.is_none() {
            self.moved_waiting = None;
        }
        let repeated = own.map_or(0, |(_, stepped)| stepped);
        pending.target_ns += targets * period;
        pending.call_ns += targets * period;
        self.glass.moved(targets * period);
        pending.glass_ns = self.glass.glass_ns;
        let pending = *pending;
        self.last_target_ns = Some(pending.target_ns);
        if due > 0 {
            self.spend_skip(pending.target_ns, false, true);
        }
        self.counts.acquire_moves += targets - due;
        self.moved = Some((pending.target_ns, targets.saturating_add(repeated)));
        Some(self.start_of(&pending))
    }

    /// The started frame's submit returned at `submitted_ns` and its present
    /// call at `returned_ns`; it is the host's frame `frame_id`, and waits
    /// for its reading (and, on the GPU-end plan, its G-time).
    pub fn on_present_called(&mut self, frame_id: u64, submitted_ns: u64, returned_ns: u64) {
        self.last_called_id = Some(frame_id);
        let Some(pending) = self.pending.as_mut().filter(|pending| !pending.called) else {
            // No frame of the pacer's: warm (F-841).
            if self.unwarmed_ids != 0 {
                self.unwarmed_ids &= !(1 << (frame_id % 64));
            }
            return;
        };
        // Its warmth by id, for its G-time (F-841): a warmed stream keeps
        // no bit set, and tests two flags.
        let unwarmed = pending.lead.unwarmed;
        if unwarmed || self.unwarmed_ids != 0 {
            let bit = 1 << (frame_id % 64);
            self.unwarmed_ids = (self.unwarmed_ids & !bit) | if unwarmed { bit } else { 0 };
        }
        pending.called = true;
        let unread = Unread {
            id: frame_id,
            target_ns: pending.target_ns,
            reserve_ns: pending.reserve_ns,
            returned_ns,
            on_grid: pending.on_grid,
            after_idle: pending.after_idle,
            lead: pending.lead,
            submitted_ns,
            gpu_ns: None,
        };
        if let Some(given_up) = self.unread[self.unread_next].replace(unread) {
            self.counts.given_up += 1;
            // A check planned on a path the window left went with that path.
            if given_up.lead.is_check() && !given_up.lead.left_path {
                self.check.take_if(|check| check.planned);
            }
        }
        self.unread_next = (self.unread_next + 1) % UNREAD_SLOTS;
    }

    /// The reading of `frame`, planned on the path the window left, `late`
    /// refreshes after its target: its landing is that path's. No floor
    /// reads it, nor the reserve (rule 4). Out of line, as
    /// [`Self::leave_path`].
    #[cold]
    #[inline(never)]
    fn left_path_reading(&self, frame: &Unread, late: i64) -> PaceReading {
        PaceReading {
            late,
            floor: self.window.floor().unwrap_or(late),
            landing: Landing::Off,
            gpu_ns: frame.gpu_ns,
            gpu_end_ns: frame
                .gpu_ns
                .map(|gpu| frame.submitted_ns.saturating_add(gpu)),
            #[cfg(feature = "metrics")]
            context: self.reading_context(frame),
        }
    }

    /// What `frame`'s reading finds ([`ReadingContext`]), asked before the
    /// reading moves the lowest floor or its recheck.
    #[cfg(feature = "metrics")]
    fn reading_context(&self, frame: &Unread) -> ReadingContext {
        let lead = match frame.lead.measure {
            Some(Measure::Check) => LeadCause::Check,
            Some(Measure::Recheck) => LeadCause::Recheck,
            Some(Measure::KeepAlive) => LeadCause::KeepAlive,
            None if frame.lead.unwarmed => LeadCause::Unwarmed,
            None if frame.after_idle && self.plan_kind != PacePlan::Call => LeadCause::AfterIdle,
            None => LeadCause::Warm,
        };
        let found = ReadingContext {
            after_idle: frame.after_idle,
            lead,
            ..ReadingContext::default()
        };
        if frame.lead.left_path {
            return found;
        }
        let state = |recheck| match recheck {
            Recheck::Armed { once, .. } => RecheckState::Armed { last: once },
            Recheck::Running { once, .. } => RecheckState::Running { last: once },
            Recheck::Done => RecheckState::Done,
        };
        ReadingContext {
            lowest: self.base,
            recheck: self.recheck.map(state),
            unconfirmed: self
                .lowered_from
                .map(|(before, recheck, _)| (before, recheck.map(state))),
            ..found
        }
    }

    /// The first reading of a frame planned on the new path: its floor
    /// starts (rule 4). Out of line, as [`Self::leave_path`].
    #[cold]
    #[inline(never)]
    fn start_path_floor(&mut self) {
        self.floor_left = false;
        self.window.clear();
        self.shallow = None;
    }

    /// The started frame made no present call (no drawable, an occluded
    /// window): the gate opens. Its target is not planned again.
    pub fn abandon(&mut self) {
        if let Some(pending) = self.pending.filter(|pending| !pending.called) {
            if pending.lead.is_check() {
                self.check = None;
            }
            self.pending = None;
        }
    }

    /// Frame `frame_id`'s reading, in presentation order: its exact
    /// presented time, or `None` when it has none. Returns how a tracked
    /// frame on the presented grid was read.
    ///
    /// Out of line: inlined into the window loop's iteration, the reading's
    /// code raised that loop's register pressure, which cost every paced
    /// frame more in moves and rebuilt constants than the call costs
    /// (F-805's step-traced read, 2026-12-12).
    #[inline(never)]
    pub fn on_reading(&mut self, frame_id: u64, presented_ns: Option<u64>) -> Option<PaceReading> {
        let slot = self
            .unread
            .iter()
            .position(|slot| slot.is_some_and(|unread| unread.id == frame_id))?;
        let frame = self.unread[slot].take()?;
        // The rise check's frame settles it, or, unread or queued, drops it.
        // A check planned on a path the window left went with that path.
        let check = if frame.lead.is_check() && !frame.lead.left_path {
            self.check.take_if(|check| check.planned)
        } else {
            None
        };
        let presented = presented_ns?;
        let previous = self.grid.anchor_ns();
        self.grid.observe(presented);
        let display = self.display?;
        if !frame.on_grid {
            return None;
        }
        let late = refreshes_after_target(presented, frame.target_ns, self.grid.period_ns())?;
        if frame.lead.left_path {
            return Some(self.left_path_reading(&frame, late));
        }
        if self.floor_left {
            self.start_path_floor();
        }
        #[cfg(feature = "metrics")]
        let context = self.reading_context(&frame);
        let before = self.window.floor();
        // A frame planned before a skip that is still draining was queued
        // behind a late one: late for a reason m cannot fix, so the
        // reserve does not read it.
        let queued =
            self.skip_due > 0 || self.judge_from.is_some_and(|from| frame.target_ns < from);
        // A shallower landing waiting for its confirmation is not read yet:
        // not by the floor, nor by the reserve. With no run open, the frame
        // not after idle and the reading not below the path's lowest, the
        // guard has nothing to do: the steady reading goes straight to the
        // floor window, and the guard's run and a lone frame's rest stay out
        // of line.
        let held = if self.shallow.is_none()
            && !frame.after_idle
            && self.base.is_none_or(|base| late >= base)
        {
            self.window.push(presented, late);
            false
        } else {
            self.shallow_reading(&frame, presented, previous, late, queued)
        };
        let read = self.window.floor();
        let floor = read.unwrap_or(late);
        if before.is_some() && read != before {
            // Before the judge reads it: the probe rule tests the new floor.
            self.restart_ladder();
        }
        // Nor does it read a frame after idle once it has a phase (rule 5).
        let idle = self.reserve.learned() && self.presented_after_idle(presented, previous);
        self.counts.off_after_idle += u64::from(idle && !queued);
        // No step down while the floor stands above the path's lowest, until
        // a probe has run there (rule 4).
        self.reserve
            .hold_descent(self.base.is_some_and(|base| floor > base) && !self.floor_probed);
        let landing = if queued || idle || held {
            Landing::Off
        } else if frame.lead.measure.is_some() {
            // A frame called at the ceiling for the rise's check says
            // nothing of m or E: the reserve does not read it (F-303). It
            // is judged against the floor its rise was read on, which its
            // own reading may have moved. A recheck's frame is led deep
            // for the pacer's verdict, not the reserve's lead (F-780 (d)):
            // judged so too, against the floor, a cost or GPU miss on it
            // stays ours.
            self.check_landing(&frame, late, check.map_or(floor, |check| check.floor))
        } else {
            // The judge of a GPU-end key reads its GPU end (ADR-050); a
            // call-lead key ignores it.
            let gpu_end = GpuEndOutcome {
                margin_ns: frame.lead.margin_ns.unwrap_or(0),
                held: frame.lead.held || frame.lead.margin_ns.is_none(),
                held_at_minimum: frame.lead.held_at_minimum && frame.lead.margin_ns.is_some(),
                predicted_ns: frame.lead.gpu_predicted_ns.unwrap_or(0),
                measured: frame
                    .gpu_ns
                    .map(|gpu| (frame.submitted_ns.saturating_add(gpu), gpu)),
            };
            // The reserve reads this frame's lateness as read above, on the
            // grid's period, against the floor read from the same
            // latenesses: one division per reading (F-340).
            self.reserve.observe_refreshes(
                &PresentedOutcome {
                    presented_ns: presented,
                    exact: true,
                    target_ns: frame.target_ns,
                    deadline_ns: add_signed(frame.target_ns, -frame.reserve_ns),
                    present_returned_ns: frame.returned_ns,
                    period_ns: display.period_ns,
                    gpu_end: Some(gpu_end),
                },
                Some(floor),
                late,
            )
        };
        if late > floor {
            self.counts.late_readings += 1;
            // A miss is late: an unwarmed one is a repeat the pre-warm cost
            // (F-856), and F-841 ruling (c)'s count.
            if landing == Landing::GpuMiss && frame.lead.unwarmed {
                self.unwarmed_gpu_miss(presented);
            }
        }
        self.judge(&frame, late, floor, landing, presented, check, held);
        if self.floor0_late.is_some() || (late > 0 && floor == 0) {
            self.track_floor0_late(late, presented, !frame.after_idle && !held);
        }
        let after = self.window.floor();
        if before.is_some() && after != before {
            self.floor_changed(before, after);
        }
        Some(PaceReading {
            late,
            floor: after.unwrap_or(floor),
            landing,
            gpu_ns: frame.gpu_ns,
            gpu_end_ns: frame
                .gpu_ns
                .map(|gpu| frame.submitted_ns.saturating_add(gpu)),
            #[cfg(feature = "metrics")]
            context,
        })
    }

    /// The level a lone frame's reading `level`, presented at `presented`,
    /// goes to the floor window at, the path's lowest floor standing at
    /// `lowest` (F-781, rule 4): its own at the lowest or deeper; below it,
    /// the lowest, unless it ends a run of lone readings below it that has
    /// [`LONE_DROP_READINGS`] or more and spans [`LONE_DROP_SPAN`] from its
    /// first: then it goes at the highest level the run read.
    fn lone_level(&mut self, level: i64, lowest: i64, presented: u64) -> i64 {
        const { assert!(LONE_DROP_READINGS <= u8::MAX as u32) };
        if level >= lowest {
            self.lone_below = None;
            return level;
        }
        let (highest, count, first) = self
            .lone_below
            .map_or((level, 1, presented), |(highest, count, first)| {
                (highest.max(level), count.saturating_add(1), first)
            });
        if u32::from(count) < LONE_DROP_READINGS
            || presented.saturating_sub(first) < LONE_DROP_SPAN_NS
        {
            self.lone_below = Some((highest, count, first));
            return lowest;
        }
        self.lone_below = None;
        highest
    }

    /// Whether a frame presented at `presented` came after idle (rule 5):
    /// more than [`IDLE_GAP_PERIODS`] refreshes after `previous`, the newest
    /// presented time before it, its gap counted in whole refreshes rounded
    /// as the grid counts one ([`PresentedGrid::observe`]): from eight and a
    /// half refreshes on. A stream exactly [`IDLE_GAP_PERIODS`] refreshes
    /// apart is one stream whatever its presented times' jitter; compared
    /// strictly with eight refreshes, about half its readings came after
    /// idle (F-710 report, minor 7). The reserve's pause test and F-775's
    /// lone frame both ask it.
    #[inline]
    fn presented_after_idle(&self, presented: u64, previous: Option<u64>) -> bool {
        let period = self.grid.period_ns();
        previous.is_some_and(|previous| {
            presented
                .saturating_sub(previous)
                .saturating_add(period / 2)
                >= (IDLE_GAP_PERIODS + 1).saturating_mul(period)
        })
    }

    /// [`Self::shallow_guard`] for a reading `late` of `frame`, presented at
    /// `presented` (the newest presented time before it `previous`), with a
    /// run open, the reading below the path's lowest or the frame after idle:
    /// the level it reads goes to the floor window. A lone frame (after idle
    /// and presented more than [`IDLE_GAP_PERIODS`] refreshes after the
    /// newest, as the reserve counts a pause, [`Self::presented_after_idle`];
    /// it ends any run), once the path has a lowest floor, is a rest there,
    /// whatever its gap (F-775); below the lowest it lowers the floor only as
    /// the last of a lone run of [`LONE_DROP_READINGS`] over
    /// [`LONE_DROP_SPAN`] ([`Self::lone_level`], F-781), and held at the
    /// lowest before that, it opens the guard's run (F-806). Whether the
    /// reading is held. Out of line: the steady reading never comes here.
    #[cold]
    #[inline(never)]
    fn shallow_reading(
        &mut self,
        frame: &Unread,
        presented: u64,
        previous: Option<u64>,
        late: i64,
        queued: bool,
    ) -> bool {
        // A stream of frames after idle (24 or 30 a second on the DELL) is
        // no rest: the floor follows its readings, which the reserve reads.
        // Nor before a lowest: the floor read before is no burst's.
        let lone = frame.after_idle && self.presented_after_idle(presented, previous);
        let lowest = self.base.filter(|_| lone);
        match (self.shallow_guard(frame, late, queued), lowest) {
            (Some(read), Some(lowest)) => {
                // A lone reading at or deeper than the lowest before a
                // lowering not yet confirmed refutes it (F-805): that lowest
                // comes back, and the floor with it (as a lone frame at the
                // lowest or deeper rests there).
                if let Some((old, ..)) = self.lowered_from.filter(|&(old, ..)| read >= old) {
                    self.restore_lowest();
                    self.window.clear();
                    self.window.push(presented, old);
                    self.window.push(presented, read);
                    return false;
                }
                let level = self.lone_level(read, lowest, presented);
                // Held at the lowest, its lone run not done, it opens the
                // guard's run (F-806): a burst's next frames below the
                // lowest wait with it, [`LONE_GUARD_READINGS`] in all.
                if read < lowest && level == lowest {
                    self.shallow = Some((read, LONE_GUARD_READINGS - 1));
                    self.shallow_untouched = true;
                }
                self.window.rest(presented, level);
                false
            }
            (Some(level), None) => {
                self.window.push(presented, level);
                false
            }
            (None, _) => true,
        }
    }

    /// The shallow-landing guard (rule 4) for a reading `late` of `frame`,
    /// `queued` or not: the level the floor window reads, or `None` while
    /// the reading waits for the ones after it. A reading below the path's
    /// lowest floor on the first frame judged after a skip or probe waits,
    /// and so does each reading below it after that one; the
    /// [`FLOOR_DROP_READINGS`]th in a row lowers the floor to the highest of
    /// them. One on a frame after a planned repeat's gap
    /// ([`Lead::unwarmed_gap`]: planned again for an unwarmed lead, or the
    /// frame right after it with a target empty before it) opens a run of
    /// [`REPEAT_GUARD_READINGS`], with a skip's mark or without, in a stream
    /// slower than the display too. A run a lone frame held at the lowest
    /// opened (F-806) lowers it on the [`LONE_GUARD_READINGS`]th, the lone
    /// frame's the first. A reading at the lowest floor or above, or a frame
    /// after idle, ends the run: a landing of the display's, not the path's
    /// (a lone frame's reading below the lowest lowers the floor only as the
    /// last of a lone run, [`LONE_DROP_READINGS`] over [`LONE_DROP_SPAN`],
    /// F-781). A run a recheck's drain opened, so ended, leaves the recheck
    /// inconclusive: a miss inside the run reads as a lone early landing
    /// does. A lone frame's run that held no reading yet ends quietly. A
    /// stream slower than the display (its frames at most
    /// [`IDLE_GAP_PERIODS`] refreshes apart, after idle or not) opens no run
    /// otherwise: a landing below the lowest there lowers the floor at once,
    /// as a steady reading does (F-781's limit).
    fn shallow_guard(&mut self, frame: &Unread, late: i64, queued: bool) -> Option<i64> {
        let below = self.base.is_some_and(|base| late < base) && !frame.after_idle;
        if let Some((level, left)) = self.shallow {
            // A run a lone frame opened that held no reading yet (F-806).
            let untouched = self.shallow_untouched;
            self.shallow_untouched = false;
            if !below {
                self.shallow = None;
                // Ended so, it ends quietly: nothing waited.
                if !untouched {
                    self.counts.shallow_dropped += 1;
                    if matches!(self.recheck, Some(Recheck::Running { .. })) {
                        self.recheck_read(false);
                    }
                }
                return Some(late);
            }
            let level = level.max(late);
            if left <= 1 {
                self.shallow = None;
                return Some(level);
            }
            // A lone frame's run holds its first reading now.
            if untouched {
                self.counts.shallow_held += 1;
            }
            self.shallow = Some((level, left - 1));
            return None;
        }
        // The first frame judged after a skip or probe (a skip's mark still
        // set), or one after a planned repeat's gap (F-841): not queued.
        if below && !queued && (frame.lead.unwarmed_gap || self.judge_from.is_some()) {
            let readings = if frame.lead.unwarmed_gap {
                REPEAT_GUARD_READINGS
            } else {
                FLOOR_DROP_READINGS
            };
            self.shallow = Some((late, readings - 1));
            self.shallow_untouched = false;
            self.counts.shallow_held += 1;
            return None;
        }
        Some(late)
    }

    /// The drain rule and the floor-rise rule for one reading of `frame`
    /// (rule 4); `check` is the rise check `frame` was called for, and
    /// `held` says the shallow guard holds the reading (no probe rule runs
    /// on it).
    #[expect(
        clippy::too_many_arguments,
        reason = "one reading's parts, read once on the reading path"
    )]
    fn judge(
        &mut self,
        frame: &Unread,
        late: i64,
        floor: i64,
        landing: Landing,
        at: u64,
        check: Option<RiseCheck>,
        held: bool,
    ) {
        if self.skip_due > 0 {
            return;
        }
        let mut first_after_skip = false;
        if let Some(from) = self.judge_from {
            if frame.target_ns < from {
                return;
            }
            self.judge_from = None;
            first_after_skip = true;
            // The first frame judged after a recheck's skip gives its
            // verdict: at the lowest, unchanged (a path back behind a miss
            // of one refresh on this frame reads so too); late, or after
            // idle, it may hide the drain. One the guard holds below the
            // lowest leaves it to the guard's run.
            if matches!(self.recheck, Some(Recheck::Running { .. })) && !held {
                // A frame whose GPU ended too late to read the path lands
                // at the lowest or later whatever the path (F-1078): no
                // verdict.
                let at_lowest = !frame.after_idle && self.base.is_some_and(|base| late <= base);
                let blind = at_lowest && Self::gpu_end_late(frame);
                self.counts.recheck_gpu_blind += u64::from(blind);
                self.recheck_read(at_lowest && !blind);
            }
        }
        if self.moved.is_some() {
            self.read_moved(frame.target_ns);
        }
        if frame.after_idle {
            // The confirming probe waits for frames that have run for
            // PROBE_FIRST_GAP without a pause, past a burst's first holds.
            if let Some(due) = self.confirm_at.as_mut() {
                *due = (*due).max(at.saturating_add(PROBE_FIRST_GAP_NS));
            }
            // Nothing was queued in front of this frame: it read the path
            // as a recheck would, and the wait for the next starts again (a
            // lone one below the lowest lowers the floor only as the last of
            // a lone run, LONE_DROP_READINGS over LONE_DROP_SPAN, F-781).
            self.recheck_at = None;
        }
        if frame.lead.is_keep_alive() {
            self.keep_alive_read(late, floor);
            return;
        }
        // A reserve, cost or GPU miss is ours: it drains, and says nothing
        // about the display's path; nor does a frame after idle say what
        // the path is for a stream of frames.
        let ours = matches!(
            landing,
            Landing::ReserveMiss | Landing::CostMiss | Landing::GpuMiss
        );
        let mut floor = floor;
        let mut proven = false;
        // A check frame that was ours to miss (its call, or its GPU end,
        // came late), or that came after idle, drops its check: it raises
        // and suspects nothing.
        let settles = !ours && landing != Landing::Off && !frame.after_idle;
        if let Some(check) = check.filter(|_| settles) {
            if late >= check.level {
                // As deep from the ceiling: the path went deeper. The
                // floor rises, and nothing steps.
                self.raise_floor(check.level, at);
                self.counts.rise_checks_deep += 1;
                floor = check.level;
            } else if late == check.floor {
                // At the floor from the ceiling: if an earlier rise check
                // already stayed at this floor without the learned reserve
                // stepping up since (and no clean recovery cleared it),
                // repeating checks cannot move it: believe the rise.
                if let Some(cur_e) = self.reserve.reserve_ns()
                    && self.kept_check.is_some_and(|(prev_e, _)| cur_e <= prev_e)
                {
                    self.raise_floor(check.level, at);
                    self.suspect = None;
                    self.counts.rise_checks_stalled += 1;
                    floor = check.level;
                } else {
                    // The lead the readings were called with was too low, or
                    // the display held them and let go in between. The next
                    // readings tell which.
                    self.kept_check = self.reserve.reserve_ns().map(|e| (e, 0));
                    self.suspect = Some(Suspect {
                        step_from_ns: check.step_from_ns,
                        left: SUSPECT_READINGS,
                    });
                    self.counts.rise_checks_kept += 1;
                }
            }
        } else if self.suspect.is_some()
            && (frame.after_idle || (landing == Landing::Off && !frame.lead.is_recheck()))
        {
            // The stream paused: what lands late in the next burst is not
            // the stall's cue, nor the lead's. A recheck's frame, read by
            // neither, is no pause (F-780 (d)).
            self.suspect = None;
        } else if let Some(suspect) = self.suspect
            && frame.lead.measure.is_none()
            && frame.reserve_ns < self.reserve.ceiling_ns().unwrap_or(i64::MAX)
        {
            if late == floor + 1 && landing == Landing::CompositorMiss {
                // Late again at the lead, by a refresh the reserve read as
                // the display's: the lead was too low. A stall that ended
                // does not come back on cue. The proof starts no rise.
                self.reserve.proven_miss(suspect.step_from_ns, at);
                self.counts.rise_checks_proven += 1;
                self.suspect = None;
                proven = true;
            } else if late == floor + 1 && landing == Landing::Clean {
                self.counts.suspects_read_clean += 1;
                self.suspect = None;
            } else if late > floor || suspect.left <= 1 {
                self.suspect = None;
            } else {
                self.suspect = Some(Suspect {
                    left: suspect.left - 1,
                    ..suspect
                });
            }
        }
        if self.kept_check.is_some() {
            self.note_kept_check_frame(frame, late, floor, landing, held);
        }
        let excess = late - floor;
        // A lowest not yet confirmed counts its steady readings (F-805): the
        // test stays here, the count out of line.
        if self.lowered_from.is_some() {
            self.confirm_lowest(frame, excess, landing, first_after_skip, floor, held);
        }
        if excess <= 0 {
            self.rise = None;
            // A held reading is not at the floor: it waits for the ones
            // after it (the shallow guard).
            if !held {
                self.at_floor(floor, at, !frame.after_idle);
            }
            return;
        }
        let by_display = !ours && !proven && !frame.after_idle;
        let run = match self.rise {
            Some((level, run)) if level == late && by_display => run + 1,
            _ => 1,
        };
        if by_display && run >= self.rise_readings {
            // Read below the ceiling, the rise is checked first: this
            // reading skips as any does, and the next frame is called at
            // the ceiling. One check at a time.
            if self.check.is_none() {
                let Some(check) = self.check_of(frame, late, floor) else {
                    self.raise_floor(late, at);
                    return;
                };
                self.check = Some(check);
                self.counts.rise_checks += 1;
            }
            self.rise = None;
        } else {
            self.rise = by_display.then_some((late, run));
        }
        self.drain(excess);
    }

    /// The skip a reading `excess` refreshes past the floor asks for
    /// ([`Self::judge`]): its queue drained.
    #[inline]
    fn drain(&mut self, excess: i64) {
        // A queue is no deeper than the drawables; more lateness is a
        // stall (a late call, a held compositor), not frames queued.
        let deepest = self
            .display
            .map_or(1, |display| u64::from(display.drawables()));
        let mut skip = excess.unsigned_abs().min(deepest);
        if let Some((moved, stepped)) = self.moved.take() {
            // A frame planned after this one was moved on its acquire (rule
            // 7): it drained `stepped` targets of the queue behind this
            // reading. With nothing left, the frames planned before it are
            // queued: judged again from it on.
            self.moved_waiting = None;
            skip = skip.saturating_sub(stepped);
            if skip == 0 {
                self.judge_from = Some(moved);
                return;
            }
        }
        self.skip_due = skip;
        self.counts.skips += 1;
        self.counts.skipped_targets += skip;
    }

    /// A reading of the frame with target `target_ns` against the moves and
    /// repeats still waiting (`moved`): at or past the newest's target, none
    /// drained the queue behind it or any after it; at or past an older
    /// part's boundary, that part did not (F-858). Out of line: only a
    /// frame moved on its acquire or planned again sets one.
    #[cold]
    #[inline(never)]
    const fn read_moved(&mut self, target_ns: u64) {
        let Some((moved, stepped)) = self.moved else {
            return;
        };
        if target_ns >= moved {
            self.moved = None;
            self.moved_waiting = None;
        } else if let Some((boundary, waiting)) = self.moved_waiting
            && target_ns >= boundary
        {
            self.moved = Some((moved, stepped.saturating_sub(waiting)));
            self.moved_waiting = None;
        }
    }

    /// Update `kept_check` on a judged reading after a rise check stayed at its
    /// floor: [`SUSPECT_READINGS`] consecutive steady clean normal frames clear
    /// it (preserving stall immunity), while any late frame resets the clean
    /// run and a frame after idle clears it. Out of line: only runs while a
    /// kept check is armed.
    #[cold]
    #[inline(never)]
    const fn note_kept_check_frame(
        &mut self,
        frame: &Unread,
        late: i64,
        floor: i64,
        landing: Landing,
        held: bool,
    ) {
        if frame.after_idle {
            self.kept_check = None;
            return;
        }
        if held || frame.lead.measure.is_some() || matches!(landing, Landing::Off) {
            return;
        }
        let Some((prev_e, clean)) = self.kept_check else {
            return;
        };
        if late > floor {
            self.kept_check = Some((prev_e, 0));
        } else if matches!(landing, Landing::Clean) {
            if clean + 1 >= SUSPECT_READINGS {
                self.kept_check = None;
            } else {
                self.kept_check = Some((prev_e, clean + 1));
            }
        }
    }

    /// Floor-0 late-share and slow-creep guard: raises floor 0 to 1 if a
    /// steady stream stays over 20% late for [`FLOOR0_LATE_FROZEN_SECS`]
    /// consecutive 1-second buckets without the learned reserve rising, or for
    /// [`FLOOR0_LATE_CREEP_SECS`] consecutive buckets even while it climbs.
    /// Out of line: steady clean floor-0 frames never enter here.
    #[cold]
    #[inline(never)]
    fn track_floor0_late(&mut self, late: i64, at: u64, steady: bool) {
        if !steady || self.base.is_none() || self.window.floor() != Some(0) {
            self.floor0_late = None;
            return;
        }
        let Some(cur_e) = self.reserve.reserve_ns() else {
            self.floor0_late = None;
            return;
        };
        let Some(at_nz) = NonZeroU64::new(at) else {
            self.floor0_late = None;
            return;
        };
        let is_late = u16::from(late > 0);
        let Some(mut state) = self.floor0_late else {
            if is_late != 0 {
                self.floor0_late = Some(Floor0Late {
                    start_ns: at_nz,
                    last_e: cur_e,
                    total: 1,
                    late: 1,
                    bad_secs: 0,
                    no_e_secs: 0,
                });
            }
            return;
        };
        let start = state.start_ns.get();
        if at < start {
            self.floor0_late = None;
            return;
        }
        if at - start < FLOOR0_LATE_BUCKET_NS {
            state.total = state.total.saturating_add(1);
            state.late = state.late.saturating_add(is_late);
            self.floor0_late = Some(state);
            return;
        }
        let bad = state.total >= FLOOR0_LATE_MIN_FRAMES
            && u32::from(state.late) * 5 > u32::from(state.total);
        if !bad {
            self.floor0_late = if is_late != 0 {
                Some(Floor0Late {
                    start_ns: at_nz,
                    last_e: cur_e,
                    total: 1,
                    late: 1,
                    bad_secs: 0,
                    no_e_secs: 0,
                })
            } else {
                None
            };
            return;
        }
        let bad_secs = state.bad_secs.saturating_add(1);
        let no_e_secs = if cur_e > state.last_e {
            0
        } else {
            state.no_e_secs.saturating_add(1)
        };
        if no_e_secs >= FLOOR0_LATE_FROZEN_SECS || bad_secs >= FLOOR0_LATE_CREEP_SECS {
            self.floor0_late = None;
            self.raise_floor(1, at);
            self.counts.floor_late_rises += 1;
            return;
        }
        self.floor0_late = Some(Floor0Late {
            start_ns: at_nz,
            last_e: cur_e,
            total: 1,
            late: is_late,
            bad_secs,
            no_e_secs,
        });
    }

    /// The floor-rise rule's rise to `level`, read at `at` (rule 4). A lowest
    /// a reading lowered and nothing confirmed yet was read too low: the
    /// lowest before it comes back (F-805). Out of line: a rise is no steady
    /// reading.
    #[cold]
    #[inline(never)]
    fn raise_floor(&mut self, level: i64, at: u64) {
        self.restart_ladder();
        self.window.clear();
        self.window.push(at, level);
        self.rise = None;
        self.shallow = None;
        self.kept_check = None;
        self.floor0_late = None;
        self.counts.floor_rises += 1;
        if self.lowered_from.is_some() {
            self.restore_lowest();
        }
    }

    /// A lowest a reading lowered was refuted (F-805, rule 4): the lowest
    /// before it comes back, with its recheck as it stood, armed if it was
    /// running (its wait doubled), done or none
    /// ([`Recheck::after_failed_lowering`]), and the recheck's wait, the lone
    /// run and the ladder start again. The floor is the caller's.
    #[cold]
    #[inline(never)]
    fn restore_lowest(&mut self) {
        let Some((old, recheck, _)) = self.lowered_from.take() else {
            return;
        };
        self.keep_alive_e = None;
        self.base = Some(old);
        // A lowest of 0 holds no recheck (F-1078): nothing lands shallower.
        self.recheck = (old > 0).then(|| Recheck::after_failed_lowering(recheck));
        self.recheck_at = None;
        self.lone_below = None;
        self.restart_ladder();
        self.counts.lowest_restores += 1;
    }

    /// One reading of `frame` at a lowest not yet confirmed (F-805, rule 4),
    /// `excess` over the `floor`. A steady one at the floor, clean, not the
    /// first judged after a skip (`first_after_skip`), not led deep, with
    /// the floor at the lowest, is one more of [`LOWEST_CONFIRM_READINGS`] in
    /// a row, the last of which confirms it; any other starts the count
    /// again; a frame after idle, or one `held` by the guard, neither counts
    /// nor ends the count. Out of line, its reading of the frame too: only
    /// while a lowering is unconfirmed, and the steady reading's inlined code
    /// stays as it was without F-805 (its steady-path read, 2026-12-11).
    #[cold]
    #[inline(never)]
    fn confirm_lowest(
        &mut self,
        frame: &Unread,
        excess: i64,
        landing: Landing,
        first_after_skip: bool,
        floor: i64,
        held: bool,
    ) {
        if held || frame.after_idle {
            return;
        }
        let Some((old, recheck, readings)) = self.lowered_from else {
            return;
        };
        let counts = excess == 0
            && landing == Landing::Clean
            && !first_after_skip
            && frame.lead.measure.is_none()
            && self.base == Some(floor);
        self.lowered_from = if !counts {
            Some((old, recheck, 0))
        } else if readings + 1 >= LOWEST_CONFIRM_READINGS {
            self.counts.lowest_confirms += 1;
            self.keep_alive_e = None;
            None
        } else {
            Some((old, recheck, readings + 1))
        };
    }

    /// The floor window's floor moved from `before` to `after` on a reading
    /// (rule 4). Out of line: the steady reading never moves the floor, and
    /// F-805's lowering branch stays out of the steady reading's inlined code
    /// (its steady-path read, 2026-12-11).
    #[cold]
    #[inline(never)]
    fn floor_changed(&mut self, before: Option<i64>, after: Option<i64>) {
        self.counts.floor_changes += 1;
        self.floor_probed = false;
        // Down, below the lowest trusted before this reading (the one before
        // a lowering not yet confirmed, F-805): the reserve keeps judging
        // against the leads read before. Read after the judge, which keeps
        // that lowest when it lowers the path's.
        let trusted = self.lowered_from.map_or(self.base, |(old, ..)| Some(old));
        if after < before
            && after
                .zip(trusted)
                .is_some_and(|(after, trusted)| after < trusted)
        {
            self.reserve.floor_lowered();
        } else {
            self.reserve.floor_moved();
        }
        // A rise read against the old floor, and a lead suspected there, go
        // with it.
        self.check.take_if(|check| Some(check.floor) != after);
        self.suspect = None;
        self.kept_check = None;
        self.floor0_late = None;
        self.recheck_frames = 0;
    }

    /// A judged reading at the floor read the path lower than its lowest,
    /// `kept`, at `base` (rule 4). Out of line: the steady reading reads it
    /// no lower.
    #[cold]
    #[inline(never)]
    fn read_lower(&mut self, kept: i64, base: i64) {
        // Read lower, and not yet confirmed (F-805): the lowest before comes
        // back on a reading against this one until LOWEST_CONFIRM_READINGS
        // confirm it. A second lowering before then keeps the first's
        // lowest, and its count starts again.
        self.lowered_from = Some(match self.lowered_from {
            Some((old, recheck, _)) => (old, recheck, 0),
            None => (kept, self.recheck, 0),
        });
        // A recheck drains one target, and the level under it can be one
        // more: a rechecked lowest is rechecked again in its turn, done or
        // not, its wait from the first again. Lone frames counted below the
        // old lowest are not below this one (F-781): their count starts
        // again. (A re-base raises the lowest: frames below the old one are
        // below it too.) On a full-screen path the new lowest is rechecked
        // whether or not the old one was (a startup lowest holds none), and
        // soon (F-1078): the frames led there tested no deeper. A lowest of
        // 0 holds no recheck: nothing lands shallower than a Fifo present
        // on its target.
        self.recheck_at = None;
        self.recheck = if base <= 0 {
            None
        } else if self.path.full_screen {
            Some(Recheck::FULL_SCREEN)
        } else {
            self.recheck.map(|_| Recheck::ARMED)
        };
        // A full-screen lowering to 0 is kept alive while E climbs
        // ([`Self::keep_alive_due`], F-1078): armed with E as it stands.
        self.keep_alive_e = if base <= 0 && self.path.full_screen {
            self.reserve.reserve_ns()
        } else {
            None
        };
        self.lone_below = None;
    }

    /// The probe rule (rule 4) for a judged reading at the floor, at `at`
    /// on the presented clock, of a frame `steady` (not after idle).
    fn at_floor(&mut self, floor: i64, at: u64, steady: bool) {
        let base = match (self.base, self.startup) {
            (Some(base), _) => base.min(floor),
            // A new grid's first judged reading probes, and so does the
            // first after a startup probe that lowered the reading: a
            // startup queue deeper than one drains a target at a time.
            (None, None) => {
                self.startup = Some((floor, false));
                return self.startup_probe();
            }
            (None, Some((level, _))) if floor < level => {
                self.startup = Some((floor, false));
                return self.startup_probe();
            }
            // One startup probe changed nothing: one more, as a hold
            // landing on a probe hides its drain.
            (None, Some((level, false))) => {
                self.startup = Some((level, true));
                return self.startup_probe();
            }
            // Two in a row changed nothing: the queue is gone, unless a
            // hold landed on each. One more probe confirms it later. On a
            // full-screen path a lowest above 0 is rechecked too, soon
            // (F-1078): no led frame tested it, and a direct path whose
            // first frames landed a refresh deep keeps that refresh until
            // one does.
            (None, Some((_, true))) => {
                self.confirm_at = Some(at.saturating_add(PROBE_FIRST_GAP_NS));
                if self.path.full_screen && floor > 0 && self.recheck.is_none() {
                    self.recheck = Some(Recheck::FULL_SCREEN);
                }
                floor
            }
        };
        if let Some(kept) = self.base.filter(|&kept| base < kept) {
            self.read_lower(kept, base);
        }
        self.base = Some(base);
        if floor <= base {
            self.probe_at = None;
            self.probe_gap_ns = PROBE_FIRST_GAP_NS;
            // Taken on a steady frame's reading, so the frame it is due on
            // is most likely steady too; dropped after idle, it is retried
            // once frames have run PROBE_FIRST_GAP again.
            if steady && self.confirm_at.is_some_and(|due| at >= due) {
                self.probe();
                self.probe_due = Some(ProbeKind::Confirm);
                return;
            }
            // A lowest floor the ladder set is rechecked on steady frames
            // once the confirmation has run; its drain is guarded, and the
            // readings after its skip give its verdict.
            if let Some(Recheck::Armed { tries, fast, .. }) = self.recheck
                && steady
                && self.confirm_at.is_none()
            {
                match self.recheck_at {
                    None => {
                        self.recheck_at = Some(at.saturating_add(Recheck::gap_ns(tries, fast)));
                    }
                    Some(due) if at >= due => self.recheck_due(fast),
                    Some(_) => {}
                }
            }
            return;
        }
        match self.probe_at {
            // The ladder's probes changed nothing: the path holds this
            // floor, and it is the path's lowest from now on. A lowest a
            // reading lowered and nothing confirmed is settled so too
            // (F-805): its floor aged out above it.
            None if self.probe_gap_ns >= LADDER_DONE_GAP_NS => {
                let lowered = self.lowered_from.take();
                self.keep_alive_e = None;
                self.base = Some(floor);
                self.probe_gap_ns = PROBE_FIRST_GAP_NS;
                self.recheck_at = None;
                self.recheck = if floor <= 0 {
                    None
                } else if let Some((old, Some(recheck), _)) = lowered
                    && old == floor
                {
                    Some(Recheck::after_failed_lowering(Some(recheck)))
                } else {
                    Some(Recheck::ARMED)
                };
                self.counts.rebases += 1;
            }
            None => self.probe_at = Some(at.saturating_add(self.probe_gap_ns)),
            Some(due) if at >= due => {
                self.probe();
                self.probe_due = Some(ProbeKind::Ladder);
            }
            Some(_) => {}
        }
    }

    /// A recheck due on a steady reading at the lowest (rule 4), `fast` if
    /// armed on a full-screen path: it runs, unless the GPU alone leaves
    /// its frames no room to read the path (F-1078): G-hat with
    /// [`RECHECK_GPU_ROOM_NS`] over the reserve's ceiling, the most lead a
    /// recheck's frame takes. Its frames would land where their GPU ends,
    /// at the lowest or later whatever the path, and two such verdicts end
    /// the rechecks blind. It stays due, and runs on the first steady
    /// reading at the lowest once G-hat is under that. Out of line: once a
    /// recheck's wait.
    #[cold]
    #[inline(never)]
    fn recheck_due(&mut self, fast: bool) {
        if self.gpu_bound() {
            self.counts.recheck_gpu_waits += 1;
            return;
        }
        self.recheck_at = None;
        self.counts.rechecks += 1;
        self.counts.full_screen_rechecks += u64::from(fast);
        self.probe();
        self.probe_due = Some(ProbeKind::Recheck);
    }

    /// Whether G-hat with [`RECHECK_GPU_ROOM_NS`] comes over the reserve's
    /// ceiling: a frame led there still ends its GPU work too late for its
    /// landing to read the path.
    fn gpu_bound(&self) -> bool {
        let Some(ceiling) = self.reserve.ceiling_ns() else {
            return false;
        };
        self.gpu_prediction().is_some_and(|predicted| {
            i64::try_from(predicted.saturating_add(RECHECK_GPU_ROOM_NS)).unwrap_or(i64::MAX)
                > ceiling
        })
    }

    /// Whether `frame`, a recheck's frame giving its verdict at its lowest,
    /// ended its GPU work too late for its landing to read the path
    /// (F-1078): later than [`RECHECK_GPU_ROOM_NS`] before its target, from
    /// its submit and its G-time; or its G-time is not known yet, on a path
    /// that reports G-times. Read at the lowest, a frame's G-time is known
    /// unless its GPU ended after the next frame's submit, past its target
    /// (an unknown G-time is the GPU's miss, as for the landing check and
    /// the reserve); the G-hat it was planned with is the G-time before
    /// such a load, and would read the frame in time. A path with no
    /// G-times is read as it lands.
    fn gpu_end_late(frame: &Unread) -> bool {
        match (frame.gpu_ns, frame.lead.gpu_predicted_ns) {
            (Some(gpu), _) => {
                frame
                    .submitted_ns
                    .saturating_add(gpu)
                    .saturating_add(RECHECK_GPU_ROOM_NS)
                    > frame.target_ns
            }
            (None, Some(_)) => true,
            (None, None) => false,
        }
    }

    /// A recheck's verdict (rule 4): `unchanged`, it is done until
    /// something re-arms it if one since it was armed afresh read so too,
    /// else it runs once more; else inconclusive (a late landing, a run the
    /// shallow guard dropped, or a frame after idle may have hidden its
    /// drain), and it runs again, keeping an unchanged reading before it.
    /// Armed again, it is due after the next steady reading at the lowest,
    /// its wait doubled ([`RECHECK_MAX_GAP`] at most). Out of line: once a
    /// recheck.
    #[cold]
    #[inline(never)]
    const fn recheck_read(&mut self, unchanged: bool) {
        let (tries, once, fast) = match self.recheck {
            Some(recheck) => (recheck.tries(), recheck.once(), recheck.fast()),
            None => (0, false, false),
        };
        self.recheck = Some(if unchanged && once {
            Recheck::Done
        } else {
            Recheck::Armed {
                tries: if tries < Recheck::doublings(fast) {
                    tries + 1
                } else {
                    tries
                },
                once: once || unchanged,
                fast,
            }
        });
        self.recheck_at = None;
        self.recheck_frames = 0;
    }

    /// A probe of the startup queue.
    const fn startup_probe(&mut self) {
        self.counts.startup_probes += 1;
        self.probe();
        self.probe_due = Some(ProbeKind::Startup);
    }

    /// The probe ladder starts again: the floor moved (rule 4). A
    /// recheck's wait runs on, and so does a probe already due (its frame
    /// waiting for its start, F-509): it runs at the new floor, and its
    /// start doubles the gap from here, the new floor's first rung.
    const fn restart_ladder(&mut self) {
        self.probe_at = None;
        self.probe_gap_ns = PROBE_FIRST_GAP_NS;
    }

    /// Skip one target to see whether the floor is a queue.
    const fn probe(&mut self) {
        self.probe_at = None;
        self.skip_due = 1;
        self.counts.probes += 1;
    }

    /// The floor, `None` before the first reading on the presented grid.
    pub const fn floor(&self) -> Option<i64> {
        self.window.floor()
    }

    /// The counts so far.
    pub const fn counts(&self) -> PaceCounts {
        self.counts
    }

    /// The presented grid.
    pub const fn grid(&self) -> &PresentedGrid {
        &self.grid
    }

    /// The reserve m is learned in.
    pub const fn reserve(&self) -> &ReserveController {
        &self.reserve
    }

    /// The display it follows.
    pub const fn display(&self) -> Option<PaceDisplay> {
        self.display
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::reserve::{PACED_MARGIN_STEP_UP, PACED_RESERVE_MIN, PACED_RESERVE_START};

    const US: u64 = 1_000;
    const MS: u64 = 1_000_000;
    /// The first refresh of a test display.
    const BASE: u64 = 1_000 * MS;
    /// A frame's work from its start to its present call.
    const WORK: u64 = MS;
    /// The most decides a test frame may take before it starts: a pacer
    /// stuck on a skip or check fails the test instead of hanging it
    /// (F-508 council T-F5).
    const DECIDE_BUDGET: u32 = 1_000;
    /// The GPU-end plan's cold start, [`PACED_RESERVE_START`], signed.
    const COLD_START: i64 = PACED_RESERVE_START.as_nanos() as i64;

    /// A pacer on the call-lead plan: the plan these tests were written for
    /// (before ADR-050). The GPU-end plan's tests use [`Pacer::new`].
    fn call_pacer() -> Pacer {
        let mut pacer = Pacer::new();
        pacer.set_plan(PacePlan::Call);
        pacer
    }

    /// Session 7's displays, at the periods their presented times showed.
    const DELL: PaceDisplay = PaceDisplay {
        id: 2,
        period_ns: 6_057_708,
        kind: RefreshKind::Fixed,
    };
    const LG: PaceDisplay = PaceDisplay {
        id: 3,
        period_ns: 13_338_291,
        kind: RefreshKind::Fixed,
    };
    const PANEL: PaceDisplay = PaceDisplay {
        id: 1,
        period_ns: 8_333_333,
        kind: RefreshKind::Adaptive,
    };

    const fn signed_ms(ms: i64) -> i64 {
        ms * MS as i64
    }

    /// A window on a vsync'd display, on a fake clock. Refresh n is at
    /// `BASE + n·T`. A present call made at c is shown on the first
    /// refresh at least `deadline` after c, at most one new frame a
    /// refresh, in order (Fifo). A held frame waits more refreshes, and
    /// the frames queued behind it with it. Each reading arrives `lag`
    /// after the glass. With a `script`, frame i lands `script[i]`
    /// refreshes after its target instead (`None`: no reading), still in
    /// order: a recorded run replayed. With drawables modelled
    /// ([`Sim::with_drawables`]), a frame's acquire waits for one.
    struct Sim {
        pacer: Pacer,
        period: u64,
        deadline: u64,
        lag: u64,
        now: u64,
        frames: u64,
        last_glass: Option<u64>,
        /// Hold the first frame started once the pacer has taken `.0`
        /// skips, for `.1` refreshes; in turn.
        holds: VecDeque<(u64, u64)>,
        /// Hold the first probe's frame (its target two or more refreshes
        /// after the previous one's) started once the pacer has taken `.0`
        /// probes, for `.1` refreshes; in turn.
        probe_holds: VecDeque<(u64, u64)>,
        script: Option<Vec<Option<i64>>>,
        queue: VecDeque<(u64, u64, Option<u64>)>,
        starts: Vec<PaceStart>,
        readings: Vec<PaceReading>,
        unjudged: u64,
        most_unread: usize,
        /// Each reading's glass, beside `readings`.
        glasses: Vec<u64>,
        /// The glass of each reading that decided a probe.
        probed_at: Vec<u64>,
        /// How late each present call is made after its instant.
        call_late: u64,
        /// Refreshes a frame after idle (its glass more than 8 refreshes
        /// after the previous one's) lands deeper, cycled frame by frame.
        idle_extra: Vec<u64>,
        /// Refreshes the compositor misses (sorted): a frame due on one
        /// reaches the glass a refresh later, and the frames queued behind
        /// it with it.
        missed: Vec<u64>,
        /// Shallow landings (the DELL in the 2026-12-08 window run): a
        /// frame planned after an empty target, with no frame queued in
        /// front of it (the frame before it on the glass by its own
        /// depth), lands a refresh shallower than the path with
        /// probability `.0` per mille, and a frame right after a shallow
        /// one with probability `.1`: drawn from [`shallow_coin`], a hash
        /// of `seed`, the frame's refresh and `shallow_run`.
        shallow: Option<(u64, u64)>,
        shallow_run: bool,
        seed: u64,
        /// Frames planned for a target before this land a refresh
        /// shallower (an arrival's first frames on the DELL).
        shallow_until: u64,
        idle_frames: usize,
        /// The path's depth: a frame's latch is its glass less this many
        /// refreshes.
        depth: u64,
        /// The drawables modelled (0: every acquire is in time), and how
        /// long after a latch the compositor gives one back.
        drawables: u64,
        release: u64,
        /// Each frame's glass and present call, by frame.
        frame_glass: Vec<Option<u64>>,
        /// The pacer's floor as each frame started, beside `starts`.
        floors: Vec<Option<i64>>,
        calls: Vec<u64>,
        /// The frames the pacer moved on their acquire (rule 7).
        moved: Vec<usize>,
        /// Frames whose build overruns, and by how much: frame `.0`'s build
        /// takes `.1` longer than its half of the work.
        overruns: Vec<(usize, u64)>,
        /// Each frame's work from its start to its present call (half its
        /// build, half its encode), as its decides are told.
        work: u64,
        /// The GPU model ([`Sim::gpu_end`]): from frame `.0` on, each
        /// frame's G-time is `.1` (none: the frames land by their call).
        /// A frame's GPU ends its G-time after its submit, and it lands by
        /// its GPU end, as a call lands by the call.
        gpu: Vec<(usize, u64)>,
        /// G-times not yet found: each frame's GPU end, id and G-time. The
        /// next frame's submit finds those ended by then, as kui-host's
        /// GPU-end poll does.
        gpu_queue: VecDeque<(u64, u64, u64)>,
        /// Each frame's GPU end, by frame (the GPU model only).
        gpu_ends: Vec<u64>,
        /// Frame by frame, the path's need in place of the one `deadline`
        /// holds (F-303's wandering latch edge): frame `id` lands `depth`
        /// refreshes after its target when called `need(id)` (signed) or
        /// more before it.
        need_of: Option<fn(u64) -> i64>,
        /// Frame by frame, how much later than its instant frame `id`'s
        /// present call is made, on top of `call_late`.
        call_late_of: Option<fn(u64) -> u64>,
        /// Frame by frame, how far (signed) frame `id`'s reading puts its
        /// presented time off its glass: a presented time's jitter (F-710
        /// report, minor 4). The reading only: where the frame lands, when
        /// its reading arrives and what the next frames find stay the
        /// Sim's own lattice (`frame_glass`); `glasses` and `probed_at`
        /// hold the readings, jitter and all.
        jitter_of: Option<fn(u64) -> i64>,
        /// Stop [`Sim::run`] before its next decide once a reading leaves
        /// the pacer in this state; `stopped` says it did.
        stop: Option<fn(&Pacer) -> bool>,
        stopped: bool,
        /// A present deadline every decide is for (F-446,
        /// [`Pacer::decide_for`]), and the pacer as the newest frame
        /// started for one found it.
        present: Option<u64>,
        present_before: Option<Pacer>,
        /// The waits decided for a present deadline.
        present_waits: u64,
        /// How late the host wakes from every wait.
        wake_late: u64,
        /// Frame by frame, whether frame `id`'s GPU work waits for the GPU
        /// to wake (F-841): its G-time is `late_start` longer, and the
        /// pacer is told so ([`Warmth::Unwarmed`]) unless `blind`.
        unwarmed_of: Option<fn(u64) -> bool>,
        late_start: u64,
        blind: bool,
        /// A frame's unwarmed-gap mark ([`Lead::unwarmed_gap`]) is cleared
        /// at its start: the positive control of F-841's guard run.
        unmarked: bool,
        /// An unwarmed frame is warm from the wake after the pacer plans it
        /// again for an unwarmed lead (the host's second chance at a moved
        /// start), and the newest frame decided with the unwarmed replans
        /// counted at its first decide.
        rewarmed: bool,
        decided: Option<(u64, u64)>,
        /// The host armed the GPU's wake for the next frame: the pacer's
        /// gate ([`Pacer::prewarm`]) read after each present call and again
        /// at an unwarmed frame's re-plan, as the window loop reads it
        /// (F-856). Not armed, a stream that models a wake
        /// (`unwarmed_of`) finds the GPU asleep on every frame
        /// (`late_start`) and tells it warm.
        armed: bool,
        /// Probability (per mille) that a frame landing one refresh past its
        /// target at `depth` is shown at the half-refresh slot instead
        /// (`target + T/2 - 500 ns`, rounding to grid 0) when that slot stays
        /// at least `T` after the previous glass.
        half_refresh_permille: u64,
        /// Force the next eligible late frame onto the half-refresh slot.
        half_refresh_next: bool,
        /// Sustained display refresh lattice shift starting at frame `.0` by
        /// signed `.1` ns.
        grid_shift_at: Option<(u64, i64)>,
    }

    impl Sim {
        /// A window on `display` whose path shows a frame `depth`
        /// refreshes after its target when its call is made `need` (signed)
        /// before the target.
        fn new(display: PaceDisplay, depth: u64, need: i64, lag: u64) -> Self {
            let mut pacer = call_pacer();
            pacer.follow(display);
            Self {
                pacer,
                period: display.period_ns,
                deadline: add_signed(depth * display.period_ns, need),
                lag,
                now: BASE,
                frames: 0,
                last_glass: None,
                holds: VecDeque::new(),
                probe_holds: VecDeque::new(),
                script: None,
                queue: VecDeque::new(),
                starts: Vec::new(),
                readings: Vec::new(),
                unjudged: 0,
                most_unread: 0,
                glasses: Vec::new(),
                probed_at: Vec::new(),
                call_late: 0,
                idle_extra: Vec::new(),
                missed: Vec::new(),
                shallow: None,
                shallow_run: false,
                seed: 0x9E37_79B9_7F4A_7C15,
                shallow_until: 0,
                idle_frames: 0,
                depth,
                drawables: 0,
                release: 0,
                frame_glass: Vec::new(),
                floors: Vec::new(),
                calls: Vec::new(),
                moved: Vec::new(),
                overruns: Vec::new(),
                work: WORK,
                gpu: Vec::new(),
                gpu_queue: VecDeque::new(),
                gpu_ends: Vec::new(),
                need_of: None,
                call_late_of: None,
                jitter_of: None,
                stop: None,
                stopped: false,
                present: None,
                present_before: None,
                present_waits: 0,
                wake_late: 0,
                unwarmed_of: None,
                late_start: 0,
                blind: false,
                unmarked: false,
                rewarmed: false,
                decided: None,
                armed: true,
                half_refresh_permille: 0,
                half_refresh_next: false,
                grid_shift_at: None,
            }
        }

        /// A window on `display` on the GPU-end plan whose frames take
        /// `gpu_ns` on the GPU and land `depth` refreshes after their target
        /// when their GPU ends `need` (signed) before it.
        fn gpu_end(display: PaceDisplay, depth: u64, need: i64, lag: u64, gpu_ns: u64) -> Self {
            let mut sim = Self::new(display, depth, need, lag);
            sim.pacer.set_plan(PacePlan::GpuEnd);
            sim.gpu = vec![(0, gpu_ns)];
            sim
        }

        /// Frame `id`'s G-time under the GPU model.
        fn gpu_time(&self, id: usize) -> Option<u64> {
            self.gpu
                .iter()
                .rev()
                .find(|&&(from, _)| from <= id)
                .map(|&(_, gpu)| gpu)
        }

        /// The window's drawables modelled: the display's count, each given
        /// back `release` after the latch of the frame after its own, so an
        /// acquire waits while all are held.
        fn with_drawables(mut self, release: u64) -> Self {
            let display = self.pacer.display().expect("a display");
            self.drawables = u64::from(display.drawables());
            self.release = release;
            self
        }

        /// When frame `id`'s drawable is free (`None`: at once): `release`
        /// after the latch of the frame `drawables - 1` before it.
        fn drawable_free(&self, id: u64) -> Option<u64> {
            if self.drawables == 0 {
                return None;
            }
            let frees = (id + 1).checked_sub(self.drawables)?;
            let glass = self.frame_glass[frees as usize]?;
            Some(glass - self.depth * self.period + self.release)
        }

        fn unread(&self) -> usize {
            self.pacer.unread.iter().flatten().count()
        }

        /// Deliver the readings due by `until`, then move the clock there.
        fn deliver(&mut self, until: u64) {
            while let Some(&(due, id, glass)) = self.queue.front()
                && due <= until
            {
                self.queue.pop_front();
                self.now = self.now.max(due);
                let probes = self.pacer.counts().probes;
                match self.pacer.on_reading(id, glass) {
                    Some(reading) => {
                        self.readings.push(reading);
                        self.glasses.extend(glass);
                        if self.pacer.counts().probes > probes {
                            self.probed_at.extend(glass);
                        }
                    }
                    None => self.unjudged += 1,
                }
                self.stopped |= self.stop.is_some_and(|stop| stop(&self.pacer));
            }
            self.now = self.now.max(until);
        }

        /// Where frame `id`, started as `start` and called at `call`,
        /// reaches the glass.
        fn glass(&mut self, id: u64, start: &PaceStart, call: u64) -> Option<u64> {
            let t = self.period;
            let mut at = match &self.script {
                Some(script) => add_signed(start.target_ns, script[id as usize]? * t as i64),
                None => {
                    let shallower = self.shallow_landing(id, start, self.depth);
                    let deadline = self
                        .need_of
                        .map_or(self.deadline, |need| add_signed(self.depth * t, need(id)))
                        - u64::from(shallower) * t;
                    let lattice = self.grid_shift_at.map_or(BASE, |(from, shift)| {
                        if id >= from {
                            add_signed(BASE, shift)
                        } else {
                            BASE
                        }
                    });
                    lattice + (call + deadline - lattice).div_ceil(t) * t
                }
            };
            if let Some(last) = self.last_glass {
                if at > last + 8 * t && !self.idle_extra.is_empty() {
                    at += self.idle_extra[self.idle_frames % self.idle_extra.len()] * t;
                    self.idle_frames += 1;
                }
                at = at.max(last + t);
            }
            if let Some(&(skips, refreshes)) = self.holds.front()
                && self.pacer.counts().skips == skips
            {
                self.holds.pop_front();
                at += refreshes * t;
            }
            let probed =
                id > 0 && start.target_ns >= self.starts[id as usize - 1].target_ns + t + t / 2;
            if let Some(&(probes, refreshes)) = self.probe_holds.front()
                && probed
                && self.pacer.counts().probes == probes
            {
                self.probe_holds.pop_front();
                at += refreshes * t;
            }
            while self.missed.binary_search(&at).is_ok() {
                at += t;
            }
            let late_one = at == start.target_ns + (self.depth + 1) * t;
            let half_slot = at.saturating_sub(t / 2 + 500);
            let gap_ok = self.last_glass.is_none_or(|last| half_slot >= last + t);
            if late_one && gap_ok {
                let trigger = if self.half_refresh_next {
                    self.half_refresh_next = false;
                    true
                } else if self.half_refresh_permille > 0 {
                    shallow_coin(self.seed, id, false) < self.half_refresh_permille
                } else {
                    false
                };
                if trigger {
                    at = half_slot;
                }
            }
            self.last_glass = Some(at);
            Some(at)
        }

        /// Whether frame `id` lands a refresh shallower than the path's
        /// `depth` (see `shallow`).
        fn shallow_landing(&mut self, id: u64, start: &PaceStart, depth: u64) -> bool {
            let t = self.period;
            if start.target_ns < self.shallow_until {
                return true;
            }
            let Some((first, next)) = self.shallow else {
                return false;
            };
            let after_empty = id > 0 && {
                let before = self.starts[id as usize - 1].target_ns;
                start.target_ns >= before + t + t / 2
                    && self
                        .last_glass
                        .is_some_and(|last| last <= before + depth * t)
            };
            let chance = if self.shallow_run {
                next
            } else if after_empty {
                first
            } else {
                0
            };
            // The refresh's own coin (common random numbers): two builds
            // that plan other frames see the same coin on the same refresh.
            let refresh = (start.target_ns.saturating_sub(BASE) + t / 2) / t;
            self.shallow_run = shallow_coin(self.seed, refresh, self.shallow_run) < chance;
            self.shallow_run
        }

        /// Run `count` more frames, or fewer if `stop` stops it. With a
        /// present deadline, each wait is checked to write nothing (but the
        /// plan it drops) and to be the start the pure solve gives. A frame
        /// that takes more than [`DECIDE_BUDGET`] decides fails the test.
        fn run(&mut self, count: u64) {
            let end = self.frames + count;
            let mut decides = 0;
            while self.frames < end && !self.stopped {
                decides += 1;
                assert!(
                    decides <= DECIDE_BUDGET,
                    "no frame started in {DECIDE_BUDGET} decides, at {}",
                    self.now
                );
                let before = self.present.map(|_| {
                    let mut pacer = self.pacer.clone();
                    pacer.plan = None;
                    pacer
                });
                let replans = self.pacer.counts().unwarmed_replans;
                if self.decided.is_none_or(|(id, _)| id != self.frames) {
                    self.decided = Some((self.frames, replans));
                }
                let rewarmed =
                    self.rewarmed && self.decided.is_some_and(|(_, first)| replans > first);
                let unwarmed = !rewarmed && self.unwarmed_of.is_some_and(|of| of(self.frames));
                let asleep = unwarmed || (!self.armed && self.unwarmed_of.is_some());
                let told = unwarmed && self.armed && !self.blind;
                let warmth = if told { Warmth::Unwarmed } else { Warmth::Warm };
                let replanned = self.pacer.counts().replans;
                match self
                    .pacer
                    .decide_with(self.now, self.work, self.present, warmth)
                {
                    PaceDecision::Start(start) => {
                        decides = 0;
                        if self.unmarked
                            && let Some(pending) = self.pacer.pending.as_mut()
                        {
                            pending.lead.unwarmed_gap = false;
                        }
                        self.present_before = before;
                        let id = self.frames;
                        self.frames += 1;
                        self.starts.push(start);
                        self.floors.push(self.pacer.floor());
                        // The frame's build (longer if it overruns), then
                        // its drawable; the pacer may move it (rule 7).
                        let overrun = self
                            .overruns
                            .iter()
                            .find(|&&(frame, _)| frame == id as usize)
                            .map_or(0, |&(_, extra)| extra);
                        let built = self.now + self.work / 2 + overrun;
                        let acquired = self.drawable_free(id).map_or(built, |free| free.max(built));
                        self.deliver(acquired);
                        let start = match self.pacer.on_acquired(built, acquired) {
                            Some(moved) => {
                                self.starts[id as usize] = moved;
                                self.moved.push(id as usize);
                                moved
                            }
                            None => start,
                        };
                        // Its encode, then its present call, held to its
                        // instant.
                        let call = start.call_ns.max(acquired + self.work / 2)
                            + self.call_late
                            + self.call_late_of.map_or(0, |late| late(id));
                        let submitted = (acquired + self.work / 2).min(call);
                        self.deliver(call);
                        self.calls.push(call);
                        let returned = call + 20 * US;
                        self.pacer.on_present_called(id, submitted, returned);
                        self.armed = self.pacer.prewarm(returned);
                        // This submit's poll finds the GPU times ended by it.
                        while let Some(&(end, done, gpu)) = self.gpu_queue.front()
                            && end <= submitted
                        {
                            self.gpu_queue.pop_front();
                            self.pacer.on_gpu_time(done, gpu);
                        }
                        let late_start = if asleep { self.late_start } else { 0 };
                        let lands_from =
                            match self.gpu_time(id as usize).map(|gpu| gpu + late_start) {
                                Some(gpu) => {
                                    let end = submitted + gpu;
                                    self.gpu_queue.push_back((end, id, gpu));
                                    self.gpu_ends.push(end);
                                    end.max(call)
                                }
                                None => call,
                            };
                        self.most_unread = self.most_unread.max(self.unread());
                        let glass = self.glass(id, &start, lands_from);
                        self.frame_glass.push(glass);
                        let due = glass.map_or(call + 3 * self.period, |at| at + self.lag);
                        let read = glass.map(|at| {
                            self.jitter_of
                                .map_or(at, |jitter| add_signed(at, jitter(id)))
                        });
                        let at = self.queue.partition_point(|&(other, ..)| other <= due);
                        self.queue.insert(at, (due, id, read));
                        self.deliver(returned);
                    }
                    PaceDecision::WaitUntil(at) => {
                        assert!(at > self.now, "a wait into the past");
                        if told && self.pacer.counts().replans > replanned {
                            self.armed = self.armed && self.pacer.prewarm(self.now);
                        }
                        if let (Some(present), Some(before)) = (self.present, &before) {
                            assert_eq!(
                                format!("{:?}", self.pacer),
                                format!("{before:?}"),
                                "a present deadline's wait writes nothing"
                            );
                            assert_eq!(
                                self.pacer.present_start(self.now, self.work, present),
                                Some(at)
                            );
                            self.present_waits += 1;
                        }
                        self.deliver(at + self.wake_late);
                    }
                    other => panic!("{other:?} at {}", self.now),
                }
            }
        }

        /// Frames until `done` holds, at most `most` of them: whether it
        /// does.
        fn run_until(&mut self, most: u64, done: impl Fn(&Self) -> bool) -> bool {
            for _ in 0..most {
                if done(self) {
                    return true;
                }
                self.run(1);
            }
            done(self)
        }

        /// One frame asked for `gap` after the clock: the readings due
        /// meanwhile arrive first. Returns when it was asked for and how it
        /// started.
        fn after_idle(&mut self, gap: u64) -> (u64, PaceStart) {
            let asked = self.now + gap;
            self.deliver(asked);
            self.run(1);
            (asked, *self.starts.last().expect("a frame started"))
        }

        /// The gaps between consecutive targets, in refreshes, from frame
        /// `from` on.
        fn target_gaps(&self, from: usize) -> Vec<u64> {
            self.starts[from..]
                .windows(2)
                .map(|pair| (pair[1].target_ns - pair[0].target_ns + self.period / 2) / self.period)
                .collect()
        }

        /// The last `n` readings' lateness.
        fn last_late(&self, n: usize) -> Vec<i64> {
            let from = self.readings.len().saturating_sub(n);
            self.readings[from..]
                .iter()
                .map(|reading| reading.late)
                .collect()
        }

        /// Each frame's depth from frame `from` on: refreshes from its
        /// target (the moved one's) to its glass.
        fn depths(&self, from: usize) -> Vec<u64> {
            (from..self.starts.len())
                .map(|id| {
                    let glass = self.frame_glass[id].expect("a glass");
                    (glass - self.starts[id].target_ns + self.period / 2) / self.period
                })
                .collect()
        }

        /// Refreshes the glass showed no new frame, from frame `from`'s glass
        /// to the newest's.
        fn glass_repeats(&self, from: usize) -> u64 {
            self.frame_glass[from..]
                .windows(2)
                .map(|pair| {
                    let gap = pair[1].expect("a glass") - pair[0].expect("a glass");
                    (gap + self.period / 2) / self.period - 1
                })
                .sum()
        }

        /// New frames on the glass a refresh, from frame `from`'s glass to
        /// frame `to - 1`'s.
        fn frames_per_refresh(&self, from: usize, to: usize) -> f64 {
            let first = self.frame_glass[from].expect("a glass");
            let last = self.frame_glass[to - 1].expect("a glass");
            (to - from - 1) as f64 * self.period as f64 / (last - first) as f64
        }

        /// The present calls made later than their instant plus the slack,
        /// from frame `from` on.
        fn late_calls(&self, from: usize) -> Vec<usize> {
            (from..self.starts.len())
                .filter(|&id| self.calls[id] > self.starts[id].call_ns + PACED_CALL_SLACK_NS)
                .collect()
        }
    }

    /// The DELL's path as session 8 read it: a frame lands a refresh after
    /// its target when its call is made 0.25 ms before the target or
    /// earlier.
    /// The shallow coin of refresh `refresh` (its index from `BASE`), a draw
    /// per mille: splitmix64's finalizer of `seed`, the refresh and whether
    /// the frame before landed shallow (`run`). A refresh's coin is the same
    /// whatever frames a build plans before it (common random numbers,
    /// F-780's Opus E2), so two builds' replays differ by their pacing, not
    /// by where a per-frame stream happens to stand.
    fn shallow_coin(seed: u64, refresh: u64, run: bool) -> u64 {
        let mut z = seed
            ^ refresh.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ u64::from(run).wrapping_mul(0xC2B2_AE3D_27D4_EB4F);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % 1_000
    }

    fn dell(lag: u64) -> Sim {
        Sim::new(DELL, 1, 250 * US as i64, lag)
    }

    /// Frame k+1 starts once frame k's present call is made and its
    /// instant has passed, with frame k's reading still out, and aims at
    /// target_k + T: no refresh is planned twice. A wake too late for the
    /// planned start re-plans for the next refresh.
    #[test]
    fn one_pending_starts_after_the_call_and_its_instant_and_never_plans_a_refresh_twice() {
        let mut pacer = call_pacer();
        assert_eq!(pacer.decide(BASE, WORK), PaceDecision::NoDisplay);
        assert_eq!(pacer.follow(DELL), 3);
        let t = DELL.period_ns;
        // A heavy frame, longer than T: frame 2's start falls before frame
        // 1's call instant, so the gate binds.
        let work = t + MS;
        let PaceDecision::Start(first) = pacer.decide(BASE, work) else {
            panic!("the first frame starts at once")
        };
        let m = first.reserve_ns;
        assert_eq!(
            m,
            (t * 3 / 4) as i64,
            "the ceiling until the phase is learned"
        );
        assert_eq!(first.call_ns, BASE + work);
        // Asked again before its present call: nothing plans that refresh.
        assert_eq!(pacer.decide(BASE + 10, work), PaceDecision::WaitForPresent);
        // A call made 2 ms early: frame 2's start (1 ms before frame 1's
        // instant) comes, and the gate holds it to the instant.
        let early = first.call_ns - 2 * MS;
        pacer.on_present_called(1, early, early);
        let planned = first.call_ns - MS;
        assert_eq!(pacer.decide(early, work), PaceDecision::WaitUntil(planned));
        assert_eq!(
            pacer.decide(planned, work),
            PaceDecision::WaitUntil(first.call_ns)
        );
        // At the instant frame 2 starts, aiming at the next refresh, with
        // frame 1 unread: one pending, not one in flight.
        let PaceDecision::Start(second) = pacer.decide(first.call_ns, work) else {
            panic!("the gate opens at frame 1's call instant")
        };
        assert_eq!(second.target_ns, first.target_ns + t);
        assert_eq!(pacer.unread.iter().flatten().count(), 1);
        // Frame 3 (light) wakes 1 ms late, more than half its work behind
        // its start: it aims a refresh later.
        pacer.on_present_called(2, second.call_ns, second.call_ns);
        let start = second.target_ns + t - m as u64 - WORK;
        assert_eq!(
            pacer.decide(second.call_ns, WORK),
            PaceDecision::WaitUntil(start)
        );
        assert_eq!(
            pacer.decide(start + MS, WORK),
            PaceDecision::WaitUntil(start + t)
        );
        let PaceDecision::Start(third) = pacer.decide(start + t, WORK) else {
            panic!("frame 3 starts at its new plan")
        };
        assert_eq!(third.target_ns, first.target_ns + 3 * t);
        let counts = pacer.counts();
        assert_eq!((counts.replans, counts.skips, counts.given_up), (1, 0, 0));
    }

    /// A started frame that makes no present call opens the gate when the
    /// host gives it up; its refresh is not planned again.
    #[test]
    fn an_abandoned_frame_opens_the_gate() {
        let mut pacer = call_pacer();
        pacer.follow(LG);
        let PaceDecision::Start(first) = pacer.decide(BASE, WORK) else {
            panic!("the first frame starts")
        };
        assert_eq!(pacer.decide(BASE, WORK), PaceDecision::WaitForPresent);
        pacer.abandon();
        let PaceDecision::WaitUntil(at) = pacer.decide(BASE, WORK) else {
            panic!("the next frame is planned")
        };
        let PaceDecision::Start(next) = pacer.decide(at, WORK) else {
            panic!("and starts")
        };
        assert_eq!(next.target_ns, first.target_ns + LG.period_ns);
    }

    /// A lead that clears the DELL's deadline: every frame lands one
    /// refresh after its target. That is the floor, not a backlog: nothing
    /// is skipped past the two startup probes' and the confirming probe's
    /// one target each, and a frame a refresh.
    #[test]
    fn a_steady_floor_of_one_refresh_skips_nothing() {
        let mut sim = dell(600 * US);
        sim.run(400);
        let counts = sim.pacer.counts();
        assert_eq!(
            (
                counts.skips,
                counts.probes,
                counts.late_readings,
                counts.replans
            ),
            (0, 3, 0, 0)
        );
        assert_eq!(counts.startup_probes, 2);
        assert_eq!((counts.given_up, counts.floor_changes), (0, 0));
        assert_eq!(sim.pacer.floor(), Some(1));
        assert!(sim.readings.iter().all(|reading| reading.late == 1));
        let gaps = sim.target_gaps(0);
        let other: Vec<_> = gaps
            .iter()
            .enumerate()
            .filter(|(_, gap)| **gap != 1)
            .collect();
        // The startup probes, then the confirming one 0.25 s (41 refreshes)
        // after the reading that ended them, and the readings' lag.
        assert_eq!(other.len(), 3, "the probes: {other:?}");
        assert_eq!(other[2].0 - other[1].0, 44, "{other:?}");
        assert!(other.iter().all(|(_, gap)| **gap == 2), "{other:?}");
        assert_eq!(sim.pacer.grid().period_ns(), DELL.period_ns);
    }

    /// The compositor holds one frame a refresh, and the frames queued
    /// behind it land a refresh late with it. The first judged reading
    /// skips one target and the queue drains; the queued frames' readings,
    /// planned before the skip, are not judged again. Held two refreshes,
    /// one skip steps over two targets.
    #[test]
    fn a_reading_at_the_floor_plus_n_skips_n_targets_once() {
        for held in [1, 2] {
            let mut sim = dell(600 * US);
            sim.run(200);
            sim.holds.push_back((0, held));
            sim.run(200);
            let counts = sim.pacer.counts();
            assert_eq!(
                (counts.skips, counts.skipped_targets, counts.floor_rises),
                (1, held, 0),
                "held {held}"
            );
            let late = sim.readings.iter().filter(|r| r.late == 1 + held as i64);
            assert!(late.count() >= 2, "held {held}: the queue was late too");
            assert_eq!(sim.pacer.floor(), Some(1));
            assert!(sim.last_late(150).iter().all(|&late| late == 1));
            // Past the startup probes, one gap is not a refresh: the skip.
            let gaps = sim.target_gaps(100);
            let other: Vec<_> = gaps.iter().filter(|&&gap| gap != 1).collect();
            assert_eq!(other, [&(1 + held)], "held {held}");
            // Only the held frame reaches the reserve; the frames queued
            // behind it do not.
            let read: Vec<_> = sim
                .readings
                .iter()
                .filter(|reading| reading.late > 1 && reading.landing != Landing::Off)
                .collect();
            assert_eq!(read.len(), 1, "held {held}: {read:?}");
        }
    }

    /// The path goes a refresh deeper at frame 200 on the DELL (from a
    /// floor of 1 T to 2 T), driven with the floor-rise readings `k`.
    fn deeper(k: u32) -> Sim {
        let mut sim = dell(600 * US);
        sim.pacer.rise_readings = k;
        sim.run(200);
        sim.deadline += DELL.period_ns;
        sim.run(400);
        sim
    }

    /// The compositor holds a frame, and then the first frame planned
    /// after its skip too: a drain that fails once. Driven with `k`.
    fn drained_twice(k: u32) -> Sim {
        let mut sim = dell(600 * US);
        sim.pacer.rise_readings = k;
        sim.run(200);
        sim.holds.extend([(0, 1), (1, 1)]);
        sim.run(400);
        sim
    }

    /// The floor-rise rule at k = 3: a path a refresh deeper costs three
    /// skips (the third reading's with the rise's check at the ceiling,
    /// which lands as deep: F-303), then 2 T is the floor and nothing more
    /// skips. Nothing steps up. Without the rule, every judged reading
    /// skips until the floor's second of 1 T readings ages out: a skip
    /// storm.
    #[test]
    fn a_floor_rise_takes_three_skips_not_a_storm() {
        let sim = deeper(FLOOR_RISE_READINGS);
        let counts = sim.pacer.counts();
        assert_eq!(
            (counts.skips, counts.skipped_targets, counts.floor_rises),
            (3, 3, 1)
        );
        assert_eq!((counts.rise_checks, counts.rise_checks_deep), (1, 1));
        assert_eq!(dell_entry(&sim).counts().steps_up, 0);
        assert_eq!(counts.floor_changes, 1);
        assert_eq!(sim.pacer.floor(), Some(2));
        assert!(sim.last_late(300).iter().all(|&late| late == 2));
        // The reserve forgot its phase when the floor moved: frames at the
        // new floor are clean to it, not a refresh late (the frames queued
        // behind a probe's skip it does not read).
        let from = sim.readings.len() - 300;
        let landings = &sim.readings[from..];
        assert!(
            landings
                .iter()
                .all(|reading| matches!(reading.landing, Landing::Clean | Landing::Off))
        );
        let clean = landings
            .iter()
            .filter(|reading| reading.landing == Landing::Clean);
        assert!(clean.count() >= 290);
        let storm = deeper(u32::MAX);
        let counts = storm.pacer.counts();
        assert!(counts.skips >= 30, "{counts:?}");
        assert_eq!(storm.pacer.floor(), Some(2), "by expiry, a second on");
    }

    /// Why k is 3. Each k costs k skips when the path really goes a
    /// refresh deeper (the k-th reading's with the rise's check), so k is
    /// as small as it can be while a drain that fails once (a hold during
    /// the drain, as in session 7's `V3P3L2-dell-r1` at frame 1529) neither
    /// raises the floor nor steps m. At k = 2 the second reading's check
    /// lands at the floor once the hold is over, and m steps up for a miss
    /// that was the compositor's; at k = 1 the check lands on the second
    /// hold and the floor rises, and the frame still queued stays, every
    /// frame a refresh later than the path needs, until a probe drains it.
    #[test]
    fn k_is_the_smallest_that_raises_nothing_on_a_drain_that_failed_once() {
        for k in 1..=4 {
            let rise = deeper(k).pacer.counts();
            assert_eq!((rise.skips, rise.floor_rises), (u64::from(k), 1), "k {k}");
            let sim = drained_twice(k);
            let counts = sim.pacer.counts();
            let raised = u64::from(k < 2);
            assert_eq!(counts.floor_rises, raised, "k {k}: {counts:?}");
            assert_eq!(
                counts.rise_checks_kept,
                u64::from(k == 2),
                "k {k}: {counts:?}"
            );
            // The startup probes, the confirming one, and one more to bring
            // a raised floor down.
            assert_eq!(counts.probes, 3 + raised, "k {k}: {counts:?}");
            assert_eq!(sim.pacer.floor(), Some(1), "k {k}");
            assert!(sim.last_late(150).iter().all(|&late| late == 1), "k {k}");
        }
        assert_eq!(FLOOR_RISE_READINGS, 3);
    }

    /// F-303's wandering latch edge (a model of the DELL from its
    /// 2026-11-23 window runs): a frame lands a refresh after its target
    /// when called 850 µs before it, and in bursts the path needs 1,050 µs.
    const fn wander_need(burst: bool) -> i64 {
        (if burst { 1_050 } else { 850 }) * US as i64
    }

    /// 80 frames of every 200 in a burst.
    const fn long_burst(id: u64) -> bool {
        id % 200 >= 120
    }

    /// 15 frames of every 100 in a burst.
    const fn short_burst(id: u64) -> bool {
        id % 100 >= 85
    }

    const fn long_need(id: u64) -> i64 {
        wander_need(long_burst(id))
    }

    const fn short_need(id: u64) -> i64 {
        wander_need(short_burst(id))
    }

    /// One call in 50, outside the bursts, made 320 µs late: the host's
    /// cost, which lands clean while m has 320 µs to spare.
    const fn long_late(id: u64) -> u64 {
        if id % 50 == 10 && !long_burst(id) {
            320 * US
        } else {
            0
        }
    }

    const fn short_late(id: u64) -> u64 {
        if id % 50 == 10 && !short_burst(id) {
            320 * US
        } else {
            0
        }
    }

    /// The most m and E may end at on the wandering edge: no ratchet past
    /// the bursts' need.
    const WANDER_M_MAX: i64 = signed_us(1_350);
    const WANDER_E_MAX: i64 = signed_us(1_250);

    /// A wandering edge's need, frame by frame.
    type Need = fn(u64) -> i64;
    /// How late a frame's present call is made, frame by frame.
    type Late = fn(u64) -> u64;

    /// 4,000 frames (24 s) of a wandering latch edge on the DELL's
    /// call-lead pacer.
    fn wandering(need: Need, late: Option<Late>) -> Sim {
        let mut sim = Sim::new(DELL, 1, 850 * US as i64, 600 * US);
        sim.need_of = Some(need);
        sim.call_late_of = late;
        sim.run(4_000);
        sim
    }

    /// The DELL's entry on the pacer's current key.
    fn dell_entry(sim: &Sim) -> crate::reserve::ReserveEntry {
        let report = sim.pacer.reserve().report();
        let key = report.current.expect("a key");
        report
            .entries
            .iter()
            .flatten()
            .find(|entry| entry.key() == key)
            .copied()
            .expect("the current key's entry")
    }

    /// F-303. On the DELL the latch edge wanders:
    /// in bursts the path needs 1,050 µs of lead where it needs 850 µs
    /// between them, and a call now and then comes 320 µs late. As m
    /// descends past 1,050 µs, the bursts' frames land a refresh deeper
    /// with their calls on time and as early as the clean frames at the
    /// same m, so the judge reads them as the compositor's, never m's. Three
    /// in a row raised the floor, and against the deeper floor every frame
    /// read on time, so m descended to its minimum and every probe there
    /// confirmed the deeper floor: a refresh deep to the end of the run.
    /// Now the third reading's rise is checked at the ceiling first; that
    /// frame lands at the floor, so m was too low: it steps up as a reserve
    /// miss, remembered, and the floor stays.
    #[test]
    fn a_wandering_latch_edge_does_not_trap_the_call_lead_pacer_a_refresh_deep() {
        let cases: [(&str, Need, Option<Late>); 4] = [
            ("long bursts, late calls", long_need, Some(long_late)),
            ("short bursts, late calls", short_need, Some(short_late)),
            ("long bursts", long_need, None),
            ("short bursts", short_need, None),
        ];
        for (name, need, late) in cases {
            let sim = wandering(need, late);
            let counts = sim.pacer.counts();
            let entry = dell_entry(&sim);
            let m = sim.pacer.reserve().reserve_ns().expect("m");
            let case = format!("{name}: m {m}, {counts:?}, {:?}", entry.counts());
            assert_eq!(sim.pacer.floor(), Some(1), "{case}");
            assert!(m >= long_need(120), "m covers the bursts: {case}");
            assert!(m <= WANDER_M_MAX, "m stops a step past them: {case}");
            assert!(entry.counts().steps_up >= 1, "{case}");
            assert!(counts.rise_checks_proven >= 1, "{case}");
            assert!(entry.counts().proven_misses >= 1, "{case}");
            assert_eq!(counts.floor_rises, 0, "{case}");
            // The late calls land a refresh deeper once m has less than
            // 320 µs to spare: the host's cost misses, which drain.
            let at_floor = sim
                .last_late(1_000)
                .iter()
                .filter(|&&late| late == 1)
                .count();
            let least = if late.is_some() { 980 } else { 1_000 };
            assert!(at_floor >= least, "{at_floor} of the last 1,000: {case}");
        }
    }

    /// The same wandering edge under the GPU-end plan (ADR-050), which has
    /// the same floor-rise rule: E learns the bursts' need and the floor
    /// stays.
    #[test]
    fn a_wandering_latch_edge_does_not_trap_the_gpu_end_pacer_a_refresh_deep() {
        let cases: [(&str, Need); 2] = [("long bursts", long_need), ("short bursts", short_need)];
        for gpu in [300 * US, 800 * US] {
            for (name, need) in cases {
                let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, gpu);
                sim.need_of = Some(need);
                sim.run(8_000);
                let counts = sim.pacer.counts();
                let entry = dell_entry(&sim);
                let e = sim.pacer.reserve().reserve_ns().expect("E");
                let case = format!("{name}, G {gpu}: E {e}, {counts:?}, {:?}", entry.counts());
                assert_eq!(sim.pacer.floor(), Some(1), "{case}");
                assert!(e >= long_need(120), "E covers the bursts: {case}");
                assert!(e <= WANDER_E_MAX, "E stops a step past them: {case}");
                assert!(counts.rise_checks_proven >= 1, "{case}");
                assert_eq!(counts.floor_rises, 0, "{case}");
                assert!(sim.last_late(1_000).iter().all(|&late| late == 1), "{case}");
            }
        }
    }

    /// A path two refreshes deep at every lead for 45 frames (270 ms), the
    /// ceiling's too: the rise's check lands as deep, so the floor rises
    /// with no step up and no miss remembered, and comes back to one
    /// refresh when the path does.
    #[test]
    fn a_path_two_deep_for_45_frames_raises_the_floor_and_steps_nothing() {
        const fn need(id: u64) -> i64 {
            let deeper = if id >= 500 && id < 545 {
                DELL.period_ns
            } else {
                0
            };
            (250 * US + deeper) as i64
        }
        let mut sim = dell(600 * US);
        sim.need_of = Some(need);
        sim.run(500);
        let before = (sim.pacer.counts(), dell_entry(&sim).counts());
        sim.run(500);
        let counts = sim.pacer.counts();
        let entry = dell_entry(&sim);
        let case = format!("{counts:?}, {:?}", entry.counts());
        assert_eq!(counts.rise_checks - before.0.rise_checks, 1, "{case}");
        assert_eq!(
            counts.rise_checks_deep - before.0.rise_checks_deep,
            1,
            "{case}"
        );
        assert_eq!(counts.rise_checks_kept, 0, "{case}");
        assert_eq!(counts.floor_rises - before.0.floor_rises, 1, "{case}");
        assert_eq!(entry.counts().steps_up, before.1.steps_up, "{case}");
        assert_eq!(entry.counts().proven_misses, 0, "{case}");
        assert_eq!(entry.miss_level(), None, "{case}");
        assert_eq!(sim.pacer.floor(), Some(1), "{case}");
        assert!(sim.last_late(300).iter().all(|&late| late == 1), "{case}");
    }

    /// The young lead window (F-244) stays on the call-lead keys: a miss
    /// the check proves in the window's first 600 frames is remembered and
    /// ends the fast descent all the same. Here the bursts need 1,450 µs
    /// from the start, so m reaches them within 300 frames.
    #[test]
    fn a_rise_check_in_the_young_window_is_remembered() {
        const fn need(id: u64) -> i64 {
            (if id % 100 >= 85 { 1_450 } else { 1_350 }) * US as i64
        }
        let mut sim = Sim::new(DELL, 1, 1_350 * US as i64, 600 * US);
        sim.need_of = Some(need);
        sim.run(500);
        let entry = dell_entry(&sim);
        let case = format!("{:?}, {:?}", sim.pacer.counts(), entry.counts());
        assert!(sim.pacer.counts().rise_checks_kept >= 1, "{case}");
        assert!(entry.counts().proven_misses >= 1, "{case}");
        assert!(entry.miss_level().is_some(), "remembered: {case}");
        sim.run(1_000);
        let m = sim.pacer.reserve().reserve_ns().expect("m");
        assert!(m >= need(85), "m {m}: {case}");
        assert_eq!(sim.pacer.floor(), Some(1));
    }

    /// A rise's check not yet planned when the next frame comes after idle
    /// is dropped: that frame says nothing of a stream's path, landing at
    /// the floor or deeper. The rise is read again, and checked again, on
    /// the stream that follows.
    #[test]
    fn a_frame_after_idle_drops_the_rise_check() {
        let mut sim = dell(600 * US);
        sim.idle_extra = vec![1];
        sim.run(300);
        sim.deadline += DELL.period_ns;
        // Stop between the reading that arms the check and the decide that
        // would plan it.
        sim.stop = Some(|pacer| pacer.check.is_some_and(|check| !check.planned));
        sim.run(100);
        assert!(sim.stopped, "a check");
        sim.stop = None;
        sim.stopped = false;
        let counts = sim.pacer.counts();
        // Asked 75 ms on, at a target's warm start: its call at the ceiling
        // is past, so only the after-idle rule keeps the frame on that
        // target, the one plan_at aims at (F-508 council T-F2).
        sim.deliver(sim.now + 60 * MS);
        let (m, _) = sim.pacer.lead_of(false);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        assert!(ceiling - m > i64::try_from(PACE_MAX_SPIN_NS.max(WORK / 2)).expect("ns"));
        let target = sim.pacer.grid.target_for(sim.now + 15 * MS);
        let asked = add_signed(target - WORK, -m);
        sim.deliver(asked);
        assert!(sim.pacer.check.is_some_and(|check| !check.planned));
        let plan = sim.pacer.plan_at_of(asked, WORK);
        assert_eq!((plan.target_ns, plan.after_idle), (target, true));
        sim.run(1);
        let start = sim.starts.last().expect("the frame after idle");
        assert_eq!(start.target_ns, target, "not moved for the check");
        sim.deliver(sim.now + 75 * MS);
        let after = sim.pacer.counts();
        assert!(sim.pacer.check.is_none());
        #[cfg(feature = "metrics")]
        assert_eq!(
            (counts.rise_checks_dropped, after.rise_checks_dropped),
            (0, 1)
        );
        assert_eq!(after.floor_rises, counts.floor_rises, "{after:?}");
        assert_eq!((after.rise_checks_deep, after.rise_checks_kept), (0, 0));
        assert_eq!(sim.pacer.floor(), Some(1));
        sim.run(100);
        let after = sim.pacer.counts();
        assert_eq!(sim.pacer.floor(), Some(2));
        assert_eq!(
            (after.rise_checks, after.rise_checks_deep),
            (2, 1),
            "{after:?}"
        );
    }

    /// A measurement arm's fixed lead is not checked: no step would move
    /// it, so the floor rises on the third reading, which skips nothing.
    #[test]
    fn a_fixed_lead_arm_raises_the_floor_unchecked() {
        let mut sim = dell(600 * US);
        sim.pacer.set_fixed_lead(Some(signed_ms(1)));
        sim.run(200);
        sim.deadline += DELL.period_ns;
        sim.run(400);
        let counts = sim.pacer.counts();
        assert_eq!(
            (counts.skips, counts.rise_checks, counts.floor_rises),
            (2, 0, 1),
            "{counts:?}"
        );
        assert_eq!(sim.pacer.floor(), Some(2));
    }

    /// The DELL's call-lead pacer with a rise's check armed and not yet
    /// planned: the path went a refresh deeper after 300 frames, and the
    /// sim stopped on the reading that armed the check.
    fn with_a_check() -> Sim {
        with_a_check_on(dell(600 * US))
    }

    /// [`with_a_check`] on `sim`.
    fn with_a_check_on(mut sim: Sim) -> Sim {
        sim.run(300);
        sim.deadline += sim.period;
        sim.stop = Some(|pacer| pacer.check.is_some_and(|check| !check.planned));
        sim.run(100);
        assert!(sim.stopped, "a check");
        sim.stop = None;
        sim.stopped = false;
        sim
    }

    /// Decide by hand from the sim's clock, waking on time, until a frame
    /// starts: the clock is then at its start. More than
    /// [`DECIDE_BUDGET`] decides fails the test.
    fn start_by_hand(sim: &mut Sim) -> PaceStart {
        for _ in 0..DECIDE_BUDGET {
            match sim.pacer.decide(sim.now, WORK) {
                PaceDecision::Start(start) => return start,
                PaceDecision::WaitUntil(at) => sim.now = at,
                other => panic!("{other:?} at {}", sim.now),
            }
        }
        panic!(
            "no frame started in {DECIDE_BUDGET} decides, at {}",
            sim.now
        );
    }

    /// Start the check's frame by hand and make its present call at its
    /// instant: returns its id and start.
    fn call_the_check(sim: &mut Sim) -> (u64, PaceStart) {
        let start = start_by_hand(sim);
        assert!(sim.pacer.check.is_some_and(|check| check.planned));
        let id = sim.frames + 1_000;
        sim.now = start.call_ns;
        sim.pacer
            .on_present_called(id, start.call_ns - 100 * US, start.call_ns + 20 * US);
        (id, start)
    }

    /// Rule 1 holds for the rise's check: a host that wakes 0.7 ms late on
    /// every wait (more than the 0.5 ms tolerance) still starts the check's
    /// frame by its second wait, called at the ceiling and with its build's
    /// time still ahead of the call. The plan at the ceiling is made once;
    /// a late wake plans it again from the wake, on a refresh it can make.
    #[test]
    fn a_host_waking_late_still_starts_the_checks_frame() {
        let mut sim = with_a_check();
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let tolerance = (WORK / 2).max(PACE_MAX_SPIN_NS);
        let mut now = sim.now;
        let mut waits = 0;
        let start = loop {
            match sim.pacer.decide(now, WORK) {
                PaceDecision::Start(start) => break start,
                PaceDecision::WaitUntil(at) => {
                    waits += 1;
                    assert!(waits <= 2, "still waiting after {waits} late wakes");
                    now = at + 700 * US;
                }
                other => panic!("{other:?}"),
            }
        };
        assert!(sim.pacer.check.is_some_and(|check| check.planned));
        assert_eq!(start.reserve_ns, ceiling);
        assert!(start.lead_held);
        assert_eq!(start.call_ns, add_signed(start.target_ns, -ceiling));
        assert!(
            start.call_ns + tolerance >= now + WORK,
            "called {} µs after the wake",
            (start.call_ns - now) / US
        );
    }

    /// A stall long enough that the check's frame is planned again after
    /// idle drops the check: that frame says nothing of a stream's path.
    #[test]
    fn a_stall_into_idle_drops_the_rise_check() {
        let mut sim = with_a_check();
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let PaceDecision::WaitUntil(at) = sim.pacer.decide(sim.now, WORK) else {
            panic!("a wait for the check's frame");
        };
        assert!(sim.pacer.plan.is_some_and(|plan| plan.lead.is_check()));
        // Woken 100 ms late, at a target's warm start: its call at the
        // ceiling is past, so only the after-idle rule keeps the frame on
        // the first target the wake can reach (F-508 council T-F2).
        let (m, _) = sim.pacer.lead_of(false);
        assert!(ceiling - m > i64::try_from(PACE_MAX_SPIN_NS.max(WORK / 2)).expect("ns"));
        let target = sim.pacer.grid.target_for(at + 100 * MS);
        sim.now = add_signed(target - WORK, -m);
        let reachable = sim.pacer.plan_at_of(sim.now, WORK);
        assert_eq!((reachable.target_ns, reachable.after_idle), (target, true));
        let start = start_by_hand(&mut sim);
        assert_eq!(start.target_ns, target, "the first target the wake reaches");
        assert!(sim.pacer.check.is_none());
        assert!(!sim.pacer.pending.expect("started").lead.is_check());
        assert!(start.reserve_ns < ceiling, "{start:?}");
    }

    /// A check whose frame was ours to miss (here its call, made 3 ms late:
    /// a cost miss) raises nothing and steps nothing: it is dropped, and
    /// the rise is read and checked again.
    #[test]
    fn a_check_frame_called_late_is_dropped() {
        let mut sim = with_a_check();
        let counts = sim.pacer.counts();
        let steps = dell_entry(&sim).counts().steps_up;
        sim.call_late = 3 * MS;
        sim.run(1);
        sim.call_late = 0;
        sim.stop = Some(|pacer| pacer.check.is_none());
        sim.run(10);
        assert!(sim.stopped, "the check settled");
        sim.stop = None;
        sim.stopped = false;
        let after = sim.pacer.counts();
        assert_eq!(after.rise_checks_deep, counts.rise_checks_deep, "{after:?}");
        assert_eq!(after.rise_checks_kept, counts.rise_checks_kept, "{after:?}");
        assert_eq!(after.floor_rises, counts.floor_rises, "{after:?}");
        assert_eq!(dell_entry(&sim).counts().steps_up, steps);
        assert_eq!(sim.pacer.floor(), Some(1));
        sim.run(100);
        let after = sim.pacer.counts();
        assert_eq!(after.rise_checks, counts.rise_checks + 1, "{after:?}");
        assert_eq!(after.rise_checks_deep, counts.rise_checks_deep + 1);
        assert_eq!(sim.pacer.floor(), Some(2));
    }

    /// Every way a check's frame can fail to settle it drops the check, so
    /// none is left to block the next: abandoned before its call, read with
    /// no presented time, read queued behind a skip, or given up unread.
    #[test]
    fn a_check_whose_frame_cannot_settle_it_is_dropped() {
        // Abandoned: no drawable, no call.
        let mut sim = with_a_check();
        start_by_hand(&mut sim);
        sim.pacer.abandon();
        assert!(sim.pacer.check.is_none(), "abandoned");

        // Read with no presented time.
        let mut sim = with_a_check();
        let (id, _) = call_the_check(&mut sim);
        assert!(sim.pacer.on_reading(id, None).is_none());
        assert!(sim.pacer.check.is_none(), "no reading");

        // Read queued: a frame planned before a skip still draining.
        let mut sim = with_a_check();
        let (id, start) = call_the_check(&mut sim);
        sim.pacer.judge_from = Some(start.target_ns + DELL.period_ns);
        sim.pacer
            .on_reading(id, Some(start.target_ns + DELL.period_ns));
        assert!(sim.pacer.check.is_none(), "queued");

        // Given up: its slot taken while its reading is still out.
        let mut sim = with_a_check();
        let (id, _) = call_the_check(&mut sim);
        let given_up = sim.pacer.counts().given_up;
        for next in 1..=UNREAD_SLOTS as u64 {
            assert!(sim.pacer.check.is_some(), "frame {next}");
            let start = start_by_hand(&mut sim);
            sim.now = start.call_ns;
            sim.pacer.on_present_called(
                id + next,
                start.call_ns - 100 * US,
                start.call_ns + 20 * US,
            );
        }
        assert!(sim.pacer.counts().given_up > given_up);
        assert!(sim.pacer.check.is_none(), "given up");
    }

    /// A new path or display drops the check, and the rise's count, with
    /// the frames in flight: a rise read on the key being left is not the
    /// next key's to check. The check's frame, planned on the path left,
    /// is read for nothing ([`Landing::Off`]): it settles nothing and the
    /// reserve does not read it. A new display starts its floor, and the
    /// probe the floor had, over.
    #[test]
    fn a_new_path_or_display_drops_the_rise_check() {
        let path = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        // Not yet planned.
        let mut sim = with_a_check();
        sim.pacer.rise = Some((2, 2));
        sim.pacer.set_path(path);
        assert!(sim.pacer.check.is_none(), "path, unplanned");
        assert_eq!(sim.pacer.rise, None);
        // Its frame called, its reading out.
        let mut sim = with_a_check();
        let (id, start) = call_the_check(&mut sim);
        sim.pacer.set_path(path);
        assert!(sim.pacer.check.is_none(), "path, in flight");
        // As if the new path planned a check of its own before the old
        // check's reading came.
        let planned = RiseCheck {
            level: 2,
            step_from_ns: None,
            floor: 1,
            planned: true,
            left: false,
        };
        sim.pacer.check = Some(planned);
        let (counts, entry) = (sim.pacer.counts(), dell_entry(&sim).counts());
        let reading = sim
            .pacer
            .on_reading(id, Some(start.target_ns + 2 * DELL.period_ns))
            .expect("a reading");
        assert_eq!(reading.landing, Landing::Off);
        assert!(
            sim.pacer.check.is_some_and(|check| check.planned),
            "the new path's check stays"
        );
        let after = sim.pacer.counts();
        assert_eq!(after.floor_rises, counts.floor_rises, "{after:?}");
        assert_eq!(after.rise_checks_deep, counts.rise_checks_deep);
        assert_eq!(dell_entry(&sim).counts(), entry, "the reserve read it");
        // Nor does the old check's frame take it when the ring gives it up
        // unread.
        let mut sim = with_a_check();
        let (id, _) = call_the_check(&mut sim);
        sim.pacer.set_path(path);
        sim.pacer.unread_next = sim
            .pacer
            .unread
            .iter()
            .position(|frame| frame.is_some_and(|frame| frame.id == id))
            .expect("in the ring");
        let start = start_by_hand(&mut sim);
        sim.pacer.check = Some(planned);
        let given_up = sim.pacer.counts().given_up;
        sim.pacer
            .on_present_called(id + 1, start.call_ns - 100 * US, start.call_ns + 20 * US);
        assert_eq!(sim.pacer.counts().given_up, given_up + 1);
        assert!(
            sim.pacer.check.is_some(),
            "given up, it leaves the new check"
        );
        // A new display.
        let mut sim = with_a_check();
        sim.pacer.floor_probed = true;
        sim.pacer.follow(LG);
        assert!(sim.pacer.check.is_none(), "display");
        assert!(!sim.pacer.floor_probed);
    }

    /// F-303's ratchet: a compositor stall of 7 to 9 frames every 2,000
    /// (12 s on the DELL) lands its first judged frames a refresh deep at
    /// every lead, the ceiling's too, and ends before the rise's check
    /// lands, at the floor. The check suspects the lead; the frames after
    /// it land on time and clear it, so nothing steps, however many stalls
    /// come. Stepping on the check alone took m to the ceiling (+3.6 ms)
    /// and E up 2.1 ms in the reviewer's run.
    #[test]
    fn a_compositor_stall_does_not_ratchet_the_lead() {
        const fn stall_need(id: u64, frames: u64) -> i64 {
            (if id >= 1_200 && id % 2_000 < frames {
                5_500
            } else {
                850
            }) * US as i64
        }
        const fn seven(id: u64) -> i64 {
            stall_need(id, 7)
        }
        const fn nine(id: u64) -> i64 {
            stall_need(id, 9)
        }
        let cases: [(&str, Need); 2] = [("7 frames", seven), ("9 frames", nine)];
        for (name, need) in cases {
            for gpu in [None, Some(300 * US)] {
                let mut sim = match gpu {
                    Some(gpu) => Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, gpu),
                    None => Sim::new(DELL, 1, 850 * US as i64, 600 * US),
                };
                sim.need_of = Some(need);
                sim.run(1_200 + 20 * 2_000);
                let counts = sim.pacer.counts();
                let entry = dell_entry(&sim);
                let lead = sim.pacer.reserve().reserve_ns().expect("m");
                let case = format!(
                    "{name}, G {gpu:?}: {lead}, {counts:?}, {:?}",
                    entry.counts()
                );
                assert!(counts.rise_checks_kept >= 10, "{case}");
                assert_eq!(counts.rise_checks_proven, 0, "{case}");
                assert_eq!(counts.rise_checks_stalled, 0, "{case}");
                assert_eq!(entry.counts().proven_misses, 0, "{case}");
                assert!(lead <= STALL_LEAD_MAX, "{case}");
                assert_eq!(sim.pacer.floor(), Some(1), "{case}");
            }
        }
    }

    /// The most m and E may end at after the stalls: where the path's
    /// 850 µs need puts them.
    const STALL_LEAD_MAX: i64 = signed_us(1_000);

    /// A suspected lead goes with the floor it was read on and with the
    /// key: a floor change or a new path clears it, and nothing steps.
    #[test]
    fn a_floor_change_or_a_new_path_clears_a_suspected_lead() {
        let suspected = || {
            let mut sim = Sim::new(DELL, 1, 850 * US as i64, 600 * US);
            sim.need_of = Some(long_need);
            sim.stop = Some(|pacer| pacer.suspect.is_some());
            sim.run(4_000);
            assert!(sim.stopped, "a lead suspected");
            sim
        };
        let mut sim = suspected();
        let proven = sim.pacer.counts().rise_checks_proven;
        sim.pacer.set_path(PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        });
        assert!(sim.pacer.suspect.is_none(), "path");
        let mut sim = suspected();
        let frame = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .copied()
            .next()
            .expect("a frame in flight");
        let floor = sim.pacer.floor();
        sim.pacer.on_reading(frame.id, Some(frame.target_ns));
        assert_ne!(sim.pacer.floor(), floor, "the floor moved");
        assert!(sim.pacer.suspect.is_none(), "floor");
        assert_eq!(sim.pacer.counts().rise_checks_proven, proven);
    }

    /// The wandering-edge sim stopped on a kept check, with a lead
    /// suspected, and one of its frames in flight called below the
    /// ceiling, to judge by hand.
    fn suspicion() -> (Sim, Unread) {
        let mut sim = Sim::new(DELL, 1, 850 * US as i64, 600 * US);
        sim.need_of = Some(long_need);
        sim.stop = Some(|pacer| pacer.suspect.is_some());
        sim.run(4_000);
        assert!(sim.stopped, "a lead suspected");
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let frame = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .copied()
            .find(|frame| !frame.lead.is_check() && frame.reserve_ns < ceiling)
            .expect("a frame in flight below the ceiling");
        (sim, frame)
    }

    /// Judge `frame` by hand, `excess` refreshes past the floor, landing
    /// `landing`.
    fn judge_by_hand(sim: &mut Sim, frame: &Unread, excess: i64, landing: Landing) {
        let floor = sim.pacer.floor().expect("a floor");
        sim.pacer.skip_due = 0;
        sim.pacer.judge_from = None;
        sim.pacer.judge(
            frame,
            floor + excess,
            floor,
            landing,
            frame.target_ns,
            None,
            false,
        );
    }

    /// A suspected lead is proven by one of the next three judged frames
    /// below the ceiling landing a refresh late, read as the display's,
    /// and cleared by three on time.
    #[test]
    fn three_judged_frames_prove_or_clear_a_suspicion() {
        for on_time in 0..=3 {
            let (mut sim, frame) = suspicion();
            let proven = sim.pacer.counts().rise_checks_proven;
            for _ in 0..on_time {
                judge_by_hand(&mut sim, &frame, 0, Landing::Clean);
            }
            assert_eq!(
                sim.pacer.suspect.is_some(),
                on_time < 3,
                "{on_time} on time"
            );
            judge_by_hand(&mut sim, &frame, 1, Landing::CompositorMiss);
            assert!(sim.pacer.suspect.is_none());
            assert_eq!(
                sim.pacer.counts().rise_checks_proven - proven,
                u64::from(on_time < 3),
                "{on_time} on time, then late"
            );
        }
    }

    /// One of our own frames late (a reserve, cost or GPU miss), or a
    /// stretch, clears a suspicion unproven; so does a frame after idle, or
    /// read off after an idle gap, late or not: the stream paused, and the
    /// next burst's first holds are not the stall's cue.
    #[test]
    fn ours_a_stretch_or_a_pause_clears_a_suspicion_unproven() {
        let cases = [
            ("reserve miss", 1, Landing::ReserveMiss, false),
            ("cost miss", 1, Landing::CostMiss, false),
            ("GPU miss", 1, Landing::GpuMiss, false),
            ("stretch", 2, Landing::Stretch, false),
            ("off after an idle gap, late", 1, Landing::Off, false),
            ("off after an idle gap, on time", 0, Landing::Off, false),
            ("after idle, late", 1, Landing::CompositorMiss, true),
            ("after idle, on time", 0, Landing::Clean, true),
        ];
        for (name, excess, landing, after_idle) in cases {
            let (mut sim, mut frame) = suspicion();
            frame.after_idle = after_idle;
            let proven = sim.pacer.counts().rise_checks_proven;
            judge_by_hand(&mut sim, &frame, excess, landing);
            assert!(sim.pacer.suspect.is_none(), "{name}");
            assert_eq!(sim.pacer.counts().rise_checks_proven, proven, "{name}");
        }
    }

    /// A frame called at the ceiling, or a check's, says nothing of the
    /// lead under suspicion: late or on time, it neither proves the
    /// suspicion nor counts toward clearing it.
    #[test]
    fn a_frame_at_the_ceiling_neither_proves_nor_counts_a_suspicion() {
        let (mut sim, frame) = suspicion();
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let left = sim.pacer.suspect.map(|suspect| suspect.left);
        let proven = sim.pacer.counts().rise_checks_proven;
        let at_ceiling = Unread {
            reserve_ns: ceiling,
            ..frame
        };
        let mut checks = frame;
        checks.lead.measure = Some(Measure::Check);
        for frame in [at_ceiling, checks] {
            judge_by_hand(&mut sim, &frame, 1, Landing::CompositorMiss);
            judge_by_hand(&mut sim, &frame, 0, Landing::Clean);
        }
        assert_eq!(sim.pacer.suspect.map(|suspect| suspect.left), left);
        assert_eq!(sim.pacer.counts().rise_checks_proven, proven);
    }

    /// The reading that proves a suspicion was the lead's miss, not the
    /// path's: it starts no rise, where the next one late does.
    #[test]
    fn a_proven_suspicion_starts_no_rise() {
        let (mut sim, frame) = suspicion();
        let proven = sim.pacer.counts().rise_checks_proven;
        judge_by_hand(&mut sim, &frame, 1, Landing::CompositorMiss);
        assert_eq!(sim.pacer.counts().rise_checks_proven, proven + 1);
        assert!(sim.pacer.rise.is_none());
        judge_by_hand(&mut sim, &frame, 1, Landing::CompositorMiss);
        assert!(sim.pacer.rise.is_some());
    }

    /// A floor that rises (its lower readings aged out) clears a
    /// suspicion as one that falls does: the lead was suspected against
    /// the old floor.
    #[test]
    fn a_floor_rise_clears_a_suspicion() {
        let (mut sim, frame) = suspicion();
        let floor = sim.pacer.floor().expect("a floor");
        let presented = frame.target_ns + (floor + 1).unsigned_abs() * DELL.period_ns;
        sim.pacer.window.clear();
        sim.pacer.window.push(presented - FLOOR_SPAN_NS - MS, floor);
        sim.pacer.window.push(presented - 10 * MS, floor + 1);
        let reading = sim
            .pacer
            .on_reading(frame.id, Some(presented))
            .expect("a reading");
        assert_eq!(reading.floor, floor + 1, "the old floor aged out");
        assert!(sim.pacer.suspect.is_none());
    }

    /// A frame of an old check given up when a newer frame is called takes
    /// no check with it that is not planned yet: that one is not its.
    #[test]
    fn a_given_up_check_frame_keeps_an_unplanned_check() {
        let mut sim = with_a_check();
        let mut old = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .copied()
            .next()
            .expect("a frame in flight");
        old.lead.measure = Some(Measure::Check);
        let next = sim.pacer.unread_next;
        sim.pacer.unread[next] = Some(old);
        sim.pacer.pending = Some(Pending {
            target_ns: old.target_ns + DELL.period_ns,
            glass_ns: old.target_ns + 2 * DELL.period_ns,
            call_ns: old.target_ns,
            reserve_ns: old.reserve_ns,
            on_grid: true,
            after_idle: false,
            lead: Lead::default(),
            called: false,
        });
        let given_up = sim.pacer.counts().given_up;
        sim.pacer
            .on_present_called(old.id + 1_000, old.target_ns, old.target_ns + 20 * US);
        assert_eq!(sim.pacer.counts().given_up, given_up + 1);
        assert!(sim.pacer.check.is_some_and(|check| !check.planned));
    }

    /// A frame planned at the ceiling for a check that is dropped before
    /// it starts (by a floor change, a new plan or path) is led again on
    /// its target, and is no check's frame.
    #[test]
    fn a_plan_left_at_the_ceiling_by_a_dropped_check_is_led_again() {
        let mut sim = with_a_check();
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
            panic!("the check's frame waits for its start");
        };
        let plan = sim.pacer.plan.expect("a plan");
        assert!(plan.lead.is_check() && plan.reserve_ns == ceiling);
        sim.pacer.check = None;
        let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
            panic!("the frame still waits for its start");
        };
        let again = sim.pacer.plan.expect("a plan");
        assert_eq!(again.target_ns, plan.target_ns);
        assert!(!again.lead.is_check());
        assert!(again.reserve_ns < ceiling, "{again:?}");
        assert!(again.start_ns > plan.start_ns);
    }

    /// A check still pending when the floor moves is dropped: its rise was
    /// read against the old floor.
    #[test]
    fn a_floor_change_drops_a_pending_check() {
        let mut sim = with_a_check();
        call_the_check(&mut sim);
        let frame = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .copied()
            .find(|frame| !frame.lead.is_check())
            .expect("a frame planned before the check's");
        let floor = sim.pacer.floor();
        sim.pacer.on_reading(frame.id, Some(frame.target_ns));
        assert_ne!(sim.pacer.floor(), floor, "the floor moved");
        assert!(sim.pacer.check.is_none());
    }

    /// A check frame read after the display went quiet past the idle gap
    /// says nothing of a stream's path: its check is dropped, raising and
    /// suspecting nothing.
    #[test]
    fn a_check_frame_read_after_idle_is_dropped() {
        let mut sim = with_a_check();
        let (id, start) = call_the_check(&mut sim);
        let counts = sim.pacer.counts();
        let late = IDLE_GAP_PERIODS + 2;
        let reading = sim
            .pacer
            .on_reading(id, Some(start.target_ns + late * DELL.period_ns))
            .expect("a reading");
        assert_eq!(reading.landing, Landing::Off);
        assert!(sim.pacer.check.is_none());
        assert!(sim.pacer.suspect.is_none());
        let after = sim.pacer.counts();
        assert_eq!(after.floor_rises, counts.floor_rises, "{after:?}");
        assert_eq!(after.rise_checks_deep, counts.rise_checks_deep);
        assert_eq!(after.rise_checks_kept, counts.rise_checks_kept);
    }

    /// The pacer judges its check frame's landing as the reserve judges
    /// its own: on time at or under the floor; a cost miss when its call
    /// came back past the slack; on the GPU-end plan a GPU miss when its
    /// G-time ran past the prediction by more than the excess or was not
    /// known; two or more refreshes late a stretch; else the display's.
    #[test]
    fn the_check_frame_is_judged_as_the_reserve_judges() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(300);
        let target_ns = sim.now;
        let frame = |returned_after: u64, gpu_ns: Option<u64>| Unread {
            id: 0,
            target_ns,
            reserve_ns: signed_us(4_000),
            returned_ns: target_ns - 4_000 * US + returned_after,
            on_grid: true,
            after_idle: false,
            lead: Lead {
                gpu_predicted_ns: Some(300 * US),
                held: true,
                measure: Some(Measure::Check),
                ..Lead::default()
            },
            submitted_ns: target_ns - 4_100 * US,
            gpu_ns,
        };
        let on_time = frame(20 * US, Some(300 * US));
        let landing = |pacer: &Pacer, frame: &Unread, late| pacer.check_landing(frame, late, 1);
        assert_eq!(landing(&sim.pacer, &on_time, 1), Landing::Clean);
        assert_eq!(landing(&sim.pacer, &on_time, 2), Landing::CompositorMiss);
        assert_eq!(landing(&sim.pacer, &on_time, 3), Landing::Stretch);
        let late_call = frame(PACED_CALL_SLACK_NS + 20 * US, Some(300 * US));
        assert_eq!(landing(&sim.pacer, &late_call, 2), Landing::CostMiss);
        let spike = frame(20 * US, Some(300 * US + GPU_MISS_EXCESS_NS + US));
        assert_eq!(landing(&sim.pacer, &spike, 2), Landing::GpuMiss);
        assert_eq!(landing(&sim.pacer, &spike, 3), Landing::GpuMiss);
        assert_eq!(
            landing(&sim.pacer, &frame(20 * US, None), 2),
            Landing::GpuMiss
        );
        sim.pacer.set_plan(PacePlan::Call);
        assert_eq!(landing(&sim.pacer, &spike, 2), Landing::CompositorMiss);
    }

    /// A check whose own reading moves the floor (the readings at the old
    /// floor age out of the window as it lands) is kept only when it lands
    /// at the floor its rise was read against: landing between that floor
    /// and the rise's level, it shows neither a deeper path nor a lead too
    /// low, and is dropped.
    #[test]
    fn a_check_is_kept_only_at_the_floor_its_rise_was_read_against() {
        let mut sim = with_a_check();
        sim.pacer.check.as_mut().expect("a check").level = 3;
        let (id, start) = call_the_check(&mut sim);
        let presented = start.target_ns + 2 * DELL.period_ns;
        sim.pacer.window.clear();
        sim.pacer.window.push(presented - FLOOR_SPAN_NS - MS, 1);
        sim.pacer.window.push(presented - 10 * MS, 3);
        let counts = sim.pacer.counts();
        let reading = sim
            .pacer
            .on_reading(id, Some(presented))
            .expect("a reading");
        assert_eq!(reading.floor, 2, "the old floor aged out");
        let after = sim.pacer.counts();
        assert_eq!(after.rise_checks_kept, counts.rise_checks_kept, "{after:?}");
        assert_eq!(after.rise_checks_deep, counts.rise_checks_deep, "{after:?}");
        assert!(sim.pacer.check.is_none());
    }

    /// A check frame landing below the floor its rise was read on (the
    /// floor fell) keeps nothing: no suspicion, and no kept check counted.
    #[test]
    fn a_check_frame_below_its_floor_is_not_kept() {
        let mut sim = with_a_check();
        let (id, start) = call_the_check(&mut sim);
        let counts = sim.pacer.counts();
        let floor = sim.pacer.check.expect("a check").floor;
        let reading = sim
            .pacer
            .on_reading(id, Some(start.target_ns))
            .expect("a reading");
        assert_eq!(reading.late, floor - 1);
        let after = sim.pacer.counts();
        assert_eq!(after.rise_checks_kept, counts.rise_checks_kept, "{after:?}");
        assert!(sim.pacer.suspect.is_none());
    }

    /// A check frame is judged against the floor its rise was read on: when
    /// its own reading ages that floor out to the check's level, a call that
    /// came back late still makes it ours, and it raises nothing.
    #[test]
    fn a_check_frame_is_judged_against_its_rises_floor() {
        let mut sim = with_a_check();
        let level = sim.pacer.check.expect("a check").level;
        let (id, start) = call_the_check(&mut sim);
        let slot = sim
            .pacer
            .unread
            .iter()
            .position(|slot| slot.is_some_and(|frame| frame.id == id))
            .expect("the check's frame");
        if let Some(frame) = sim.pacer.unread[slot].as_mut() {
            frame.returned_ns = start.call_ns + 3 * MS;
        }
        let presented = start.target_ns + level.unsigned_abs() * DELL.period_ns;
        sim.pacer.window.clear();
        sim.pacer.window.push(presented - FLOOR_SPAN_NS - MS, 1);
        sim.pacer.window.push(presented - 10 * MS, level);
        let counts = sim.pacer.counts();
        let reading = sim
            .pacer
            .on_reading(id, Some(presented))
            .expect("a reading");
        assert_eq!(reading.floor, level, "the old floor aged out");
        assert_eq!(reading.landing, Landing::CostMiss);
        let after = sim.pacer.counts();
        assert_eq!(after.rise_checks_deep, counts.rise_checks_deep, "{after:?}");
        assert_eq!(after.floor_rises, counts.floor_rises, "{after:?}");
    }

    /// The floor moving takes back the probe it had: on a floor raised
    /// again, m holds until a probe has run there.
    #[test]
    fn a_floor_change_takes_back_the_probe() {
        let mut sim = dell(600 * US);
        sim.run(300);
        sim.deadline += DELL.period_ns;
        sim.run(20);
        assert_eq!(sim.pacer.floor(), Some(2));
        sim.pacer.probe_at = Some(sim.now);
        sim.stop = Some(|pacer| pacer.floor_probed);
        sim.run(600);
        assert!(sim.stopped, "probed");
        sim.stopped = false;
        sim.deadline += DELL.period_ns;
        sim.stop = Some(|pacer| pacer.floor() == Some(3));
        sim.run(100);
        assert!(sim.stopped, "a deeper floor");
        assert!(!sim.pacer.floor_probed);
    }

    /// On the GPU-end plan a kept check steps E from the lead the rise was
    /// read at only when that lead was E's: planned with E, or held at the
    /// call minimum (E too low for it). A lead held at the ceiling, cold, or
    /// from another key steps nothing. On the call-lead plan it steps m
    /// from the frame's own m.
    #[test]
    fn a_check_steps_e_only_from_es_own_lead() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(300);
        let frame = |held: bool, held_at_minimum: bool| Unread {
            id: 0,
            target_ns: sim.now,
            reserve_ns: signed_us(900),
            returned_ns: sim.now,
            on_grid: true,
            after_idle: false,
            lead: Lead {
                margin_ns: Some(signed_us(300)),
                held,
                held_at_minimum,
                ..Lead::default()
            },
            submitted_ns: sim.now,
            gpu_ns: None,
        };
        let step_from = |pacer: &Pacer, frame: &Unread| {
            pacer.check_of(frame, 2, 1).expect("a check").step_from_ns
        };
        assert_eq!(
            step_from(&sim.pacer, &frame(false, false)),
            Some(signed_us(300))
        );
        assert_eq!(
            step_from(&sim.pacer, &frame(true, true)),
            Some(signed_us(300))
        );
        assert_eq!(step_from(&sim.pacer, &frame(true, false)), None);
        sim.pacer.set_plan(PacePlan::Call);
        assert_eq!(
            step_from(&sim.pacer, &frame(true, false)),
            Some(signed_us(900))
        );
    }

    /// A raised floor's probe falls due on frames that each come after idle
    /// (a stream 5 refreshes apart: 33 frames a second on the DELL). No
    /// queue stands in front of them, so the probe counts as run, and m
    /// descends against the floor they read.
    #[test]
    fn a_probe_due_after_idle_lets_m_descend() {
        let mut sim = dell(600 * US);
        sim.run(300);
        sim.deadline += DELL.period_ns;
        sim.run(20);
        assert_eq!(sim.pacer.floor(), Some(2));
        assert!(!sim.pacer.floor_probed);
        let (steps, m) = (
            dell_entry(&sim).counts().steps_down,
            sim.pacer.reserve().reserve_ns().expect("m"),
        );
        for _ in 0..3_000 {
            sim.after_idle(5 * DELL.period_ns);
        }
        assert_eq!(sim.pacer.floor(), Some(2));
        assert!(sim.pacer.floor_probed);
        assert!(dell_entry(&sim).counts().steps_down > steps);
        assert!(sim.pacer.reserve().reserve_ns().expect("m") < m);
    }

    /// No step down while the floor stands above the path's lowest, until a
    /// probe has run there: m does not descend on frames read against a
    /// floor no probe has tested.
    #[test]
    fn m_holds_while_a_raised_floor_waits_for_its_probe() {
        let mut sim = dell(600 * US);
        sim.run(300);
        sim.deadline += DELL.period_ns;
        sim.run(20);
        assert_eq!(sim.pacer.floor(), Some(2));
        // Hold off the probe for a minute.
        sim.pacer.probe_at = Some(sim.now + 60_000 * MS);
        let steps = dell_entry(&sim).counts().steps_down;
        sim.run(1_200);
        assert_eq!(dell_entry(&sim).counts().steps_down, steps, "held");
        // The probe runs, the path is still deep: the descent goes on.
        sim.pacer.probe_at = Some(sim.now);
        sim.run(600);
        assert_eq!(sim.pacer.floor(), Some(2));
        assert!(
            dell_entry(&sim).counts().steps_down > steps,
            "after the probe"
        );
    }

    /// Readings 7 ms after the glass on the DELL: two and three frames are
    /// unread at once. Every one reaches the grid and the judge.
    #[test]
    fn every_unread_frame_reaches_the_grid_and_the_judge() {
        let mut sim = dell(7 * MS);
        sim.run(300);
        assert!(sim.most_unread >= 2, "{}", sim.most_unread);
        // Every frame whose reading is still out is tracked.
        assert_eq!(sim.unread(), sim.queue.len());
        let outstanding = sim.queue.len() as u64;
        // Only the frames planned before the first presented time go
        // unjudged: frame 0 reaches the glass two refreshes in and its
        // reading 7 ms later, by when four frames are planned.
        assert_eq!(sim.unjudged, 4);
        assert_eq!(
            sim.readings.len() as u64 + sim.unjudged,
            sim.frames - outstanding
        );
        assert_eq!(sim.pacer.grid().samples(), GRID_SAMPLES);
        assert_eq!(sim.pacer.counts().given_up, 0);

        // Two frames unread: the older reading reaches the grid and the
        // floor against its own target, and so does the newer one.
        let mut sim = dell(600 * US);
        sim.run(50);
        let samples = sim.pacer.grid().samples();
        let mut pacer = sim.pacer.clone();
        let t = DELL.period_ns;
        let mut now = sim.now;
        let mut called = Vec::new();
        for id in [100, 101] {
            let start = by_hand(&mut pacer, now, None);
            pacer.on_present_called(id, start.call_ns + 20 * US, start.call_ns + 20 * US);
            now = start.call_ns + 20 * US;
            called.push(start);
        }
        assert_eq!(pacer.unread.iter().flatten().count(), 2 + sim.unread());
        let first = pacer.on_reading(100, Some(called[0].target_ns + 2 * t));
        assert_eq!(first.map(|reading| reading.late), Some(2));
        let second = pacer.on_reading(101, Some(called[1].target_ns + 2 * t));
        assert_eq!(second.map(|reading| reading.late), Some(2));
        assert!(pacer.grid().samples() >= samples.min(GRID_SAMPLES - 1));
        assert_eq!(pacer.grid().anchor_ns(), Some(called[1].target_ns + 2 * t));
        assert_eq!(pacer.counts().late_readings, 2);
    }

    /// The LG's path as session 8 read it takes a call up to 0.5 ms after
    /// the target (its floor stepped up between leads 0 and −1 ms); here,
    /// up to 3 ms after it. From its 1.5 ms start m is learned down to its
    /// 0.5 ms minimum and stops there, with no miss. With the minimum moved
    /// below zero (the signed path, for when the evidence moves it), m
    /// descends through zero, misses once below the need, steps back up by
    /// 0.25 ms (a quarter of a negative m is no step) and stays above the
    /// remembered miss, and each call goes after its target. The floor holds
    /// at 1 T in both.
    #[test]
    fn m_stops_at_its_minimum_and_a_negative_m_calls_after_the_target() {
        let need = -signed_ms(3);
        let mut sim = Sim::new(LG, 1, need, MS);
        sim.run(4_000);
        let reserve = sim.pacer.reserve();
        assert_eq!(
            reserve.reserve_ns(),
            Some(PACED_RESERVE_MIN.as_nanos() as i64)
        );
        let entry = reserve.report().entries[0].expect("the LG's entry");
        assert_eq!(
            (entry.counts().steps_up, entry.counts().reserve_misses),
            (0, 0)
        );
        assert_eq!(sim.pacer.floor(), Some(1));

        let mut sim = Sim::new(LG, 1, need, MS);
        sim.pacer
            .reserve
            .set_paced_minimum(-((LG.period_ns / 2) as i64));
        sim.run(16_000);
        let reserve = sim.pacer.reserve();
        let m = reserve.reserve_ns().expect("the LG's key");
        assert!((need..=need + 250 * US as i64).contains(&m), "m {m}");
        let entry = reserve.report().entries[0].expect("the LG's entry");
        assert_eq!(entry.counts().steps_up, 1, "{:?}", entry.counts());
        assert_eq!(entry.counts().cost_misses, 0);
        let last = sim.starts.last().expect("frames");
        assert_eq!(last.reserve_ns, m);
        assert!(last.call_ns > last.target_ns, "the call after its target");
        assert_eq!(sim.pacer.floor(), Some(1));
        let counts = sim.pacer.counts();
        assert!(counts.skips <= 2, "{counts:?}");
        assert_eq!(counts.floor_rises, 0);
    }

    /// Frames 250 ms apart on the DELL for 10 s, most landing a refresh
    /// deeper than the first (as the DELL's frames after idle did on
    /// glass): m stays where the first judged frame taught the phase. Read by the reserve, each
    /// deeper frame after a cleaner one was a reserve miss, m 1.5 → 3.66 ms.
    #[test]
    fn m_does_not_rise_over_10_s_of_frames_250_ms_apart() {
        let mut sim = dell(600 * US);
        sim.idle_extra = vec![0, 1, 1, 1];
        sim.run(1);
        let m: Vec<i64> = (0..40)
            .map(|_| sim.after_idle(250 * MS).1.reserve_ns)
            .collect();
        sim.deliver(sim.now + 250 * MS);
        let ceiling = (DELL.period_ns * 3 / 4) as i64;
        let start = PACED_RESERVE_START.as_nanos() as i64;
        assert_eq!(m[0], ceiling, "the ceiling until the phase is learned");
        assert!(m[1..].iter().all(|&m| m == start), "{m:?}");
        assert_eq!(sim.pacer.reserve().reserve_ns(), Some(start));
        let deeper = sim.readings.iter().filter(|r| r.late > r.floor).count();
        assert!(deeper >= 20, "{deeper} readings above the floor");
        assert_eq!(sim.pacer.counts().off_after_idle, 39);
    }

    /// m still learns from a steady stream, and from one with pauses under
    /// [`IDLE_GAP_PERIODS`]; frames after a longer pause are not read.
    #[test]
    fn m_still_learns_from_steady_frames() {
        let paused = |pause| {
            let mut sim = dell(600 * US);
            for _ in 0..30 {
                sim.run(80);
                sim.after_idle(pause);
            }
            sim.deliver(sim.now + pause);
            sim
        };
        for (pause, off) in [(25 * MS, 0), (100 * MS, 30)] {
            let sim = paused(pause);
            let m = sim.pacer.reserve().reserve_ns().expect("the DELL's key");
            assert!(
                m <= PACED_RESERVE_START.as_nanos() as i64 - 500 * US as i64,
                "pause {pause}: m {m}"
            );
            assert_eq!(sim.pacer.counts().off_after_idle, off, "pause {pause}");
        }
    }

    /// Why the idle gap is 8 periods: every steady case the tests drive
    /// (holds, failed drains, a deeper path, startup queues, late calls, on
    /// each display) keeps its consecutive presented gaps under it, and a
    /// quarter second of idle is far above it on the slowest display.
    #[test]
    fn the_idle_gap_is_above_every_steady_gap() {
        let mut held = dell(600 * US);
        held.run(200);
        held.holds.extend([(0, 2), (1, 2), (2, 1)]);
        held.run(400);
        let mut late = Sim::new(PANEL, 1, 0, MS);
        late.call_late = 3 * MS;
        late.run(400);
        let mut lg = Sim::new(LG, 2, 0, MS);
        lg.run(400);
        let deeper = deeper(FLOOR_RISE_READINGS);
        let drained = drained_twice(FLOOR_RISE_READINGS);
        let sims = [&held, &late, &lg, &deeper, &drained];
        let widest = sims
            .iter()
            .flat_map(|sim| {
                sim.glasses
                    .windows(2)
                    .map(|pair| (pair[1] - pair[0]).div_ceil(sim.period))
            })
            .max()
            .expect("readings");
        assert!(widest >= 3, "a held frame's gap: {widest}");
        assert!(widest < IDLE_GAP_PERIODS, "a steady gap of {widest}");
        const { assert!(250 * MS / LG.period_ns > 2 * IDLE_GAP_PERIODS) };
        assert!(
            sims.iter()
                .all(|sim| sim.pacer.counts().off_after_idle == 0)
        );
    }

    /// A wake up to half the work, or the wait's 0.25 ms spin if that is
    /// more, keeps the frame's refresh; a later one plans the frame again,
    /// and a frame planned again and woken late again starts at once: a
    /// host that always wakes late still makes every frame.
    #[test]
    fn a_late_wake_re_plans_and_never_stalls() {
        let t = DELL.period_ns;
        for (work, late) in [(0, 1), (0, 240 * US), (200 * US, 240 * US), (MS, 400 * US)] {
            let mut pacer = call_pacer();
            pacer.follow(DELL);
            let PaceDecision::Start(first) = pacer.decide(BASE, work) else {
                panic!("the first frame starts")
            };
            pacer.on_present_called(1, first.call_ns, first.call_ns);
            let PaceDecision::WaitUntil(at) = pacer.decide(first.call_ns, work) else {
                panic!("the second frame is planned")
            };
            let PaceDecision::Start(second) = pacer.decide(at + late, work) else {
                panic!("work {work}, {late} late: it starts")
            };
            assert_eq!(second.target_ns, first.target_ns + t);
            assert_eq!(pacer.counts().replans, 0);
        }
        // A host always 300 µs late, with no work estimate: every wake is
        // past the tolerance, and every frame still starts.
        let mut pacer = call_pacer();
        pacer.follow(DELL);
        let mut now = BASE;
        let mut started = 0;
        for _ in 0..1_000 {
            match pacer.decide(now, 0) {
                PaceDecision::Start(start) => {
                    started += 1;
                    assert!(start.target_ns > now, "a refresh still ahead");
                    now = now.max(start.call_ns) + 300 * US;
                    pacer.on_present_called(started, now, now);
                }
                PaceDecision::WaitUntil(at) => now = at + 300 * US,
                other => panic!("{other:?}"),
            }
        }
        let replans = pacer.counts().replans;
        assert!(started >= 300, "{started} frames");
        assert!(
            replans <= 2 * started,
            "each frame re-planned twice at most"
        );
    }

    /// A host that stalls on a frame planned again (20 ms, 0.5 s, 5 s)
    /// starts it at once on a refresh still ahead: it lands at the floor,
    /// and nothing skips.
    #[test]
    fn a_stall_on_a_re_planned_frame_starts_ahead_and_skips_nothing() {
        for stall in [0, 20 * MS, 500 * MS, 5_000 * MS] {
            let mut sim = dell(600 * US);
            sim.run(300);
            let PaceDecision::WaitUntil(at) = sim.pacer.decide(sim.now, WORK) else {
                panic!("the next frame is planned")
            };
            // Woken 0.8 ms late: planned again for the next refresh.
            sim.deliver(at + 800 * US);
            let PaceDecision::WaitUntil(again) = sim.pacer.decide(sim.now, WORK) else {
                panic!("planned again")
            };
            // Then the host stalls before it wakes.
            sim.deliver(again + stall);
            let (now, before) = (sim.now, sim.pacer.counts());
            sim.run(1);
            let start = sim.starts.last().expect("it started");
            assert!(start.target_ns > now + WORK, "stall {stall}: {start:?}");
            sim.run(200);
            let counts = sim.pacer.counts();
            assert_eq!(counts.skips, before.skips, "stall {stall}: {counts:?}");
            assert!(sim.readings.iter().all(|reading| reading.late == 1));
        }
    }

    /// A call made 30 ms late lands five refreshes past the floor: a stall,
    /// not a queue, which is never deeper than the drawables. It skips the
    /// DELL's three targets, not five.
    #[test]
    fn a_skip_is_at_most_the_drawables() {
        let mut sim = dell(600 * US);
        sim.run(300);
        let before = sim.pacer.counts();
        sim.call_late = 30 * MS;
        sim.run(1);
        sim.call_late = 0;
        sim.run(200);
        let counts = sim.pacer.counts();
        assert!(sim.readings.iter().any(|reading| reading.late >= 5));
        assert_eq!(counts.skips - before.skips, 1, "{counts:?}");
        assert_eq!(
            counts.skipped_targets - before.skipped_targets,
            u64::from(DELL.drawables())
        );
        assert!(sim.last_late(150).iter().all(|&late| late == 1));
    }

    /// Frames 250 ms apart on the DELL, each landing a refresh deeper
    /// than a steady frame: each reading above the floor sets a skip. Each
    /// is a rest for the floor (F-775), so the floor stays the burst's and
    /// no probe comes due (before F-775 the idle frames' own floor took
    /// over once the burst's readings aged out, and probes came due). None
    /// is applied: every frame aims at the first refresh it can make.
    #[test]
    fn a_skip_set_before_an_idle_gap_is_not_applied_after_it() {
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.idle_extra = vec![1];
        let before = sim.pacer.counts();
        for frame in 0..40 {
            let (asked, start) = sim.after_idle(250 * MS);
            let first = asked + WORK + start.reserve_ns.unsigned_abs() + DELL.period_ns;
            assert!(
                start.target_ns < first,
                "idle frame {frame} aims {} T after the first refresh it could make",
                (start.target_ns + DELL.period_ns - first) / DELL.period_ns
            );
        }
        let counts = sim.pacer.counts();
        assert!(counts.late_readings > before.late_readings);
        assert_eq!(counts.probes, before.probes, "the burst's floor is kept");
        assert_eq!(sim.pacer.floor(), Some(1));
        let due = counts.skipped_targets - before.skipped_targets + counts.probes - before.probes;
        assert_eq!(counts.dropped_after_idle, due, "every one dropped");
        // A steady frame after the idle frames still drains a queue.
        sim.idle_extra.clear();
        sim.run(200);
        sim.holds.push_back((sim.pacer.counts().skips, 1));
        let skips = sim.pacer.counts().skips;
        sim.run(100);
        assert_eq!(sim.pacer.counts().skips, skips + 1);
        assert_eq!(sim.last_late(50), vec![1; 50]);
    }

    /// Frames 75 ms apart on the DELL, each a refresh deeper than the
    /// steady frames read within the last second: three judged readings in
    /// a row at one level above the floor, which would raise it, but none
    /// counts.
    #[test]
    fn the_floor_rise_rule_ignores_a_frame_after_idle() {
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.idle_extra = vec![1];
        let rises = sim.pacer.counts().floor_rises;
        for _ in 0..6 {
            sim.after_idle(75 * MS);
        }
        sim.deliver(sim.now + 75 * MS);
        assert_eq!(sim.last_late(6), vec![2; 6]);
        assert_eq!(sim.pacer.counts().floor_rises, rises);
        assert_eq!(sim.pacer.floor(), Some(1));
        // A steady stream at that level still raises it.
        let steady = deeper(FLOOR_RISE_READINGS);
        assert_eq!(steady.pacer.counts().floor_rises, 1);
    }

    /// A rest of 2 s keeps the floor: a burst whose first frame lands a
    /// refresh deeper skips once and is at the floor within drawables + 2
    /// frames, on every display, with no probe and no floor change. Before,
    /// that first frame was the floor, and here 45 of the DELL's frames
    /// landed a refresh late until a probe drained them. A path that really
    /// went a refresh deeper over the rest still becomes the floor.
    #[test]
    fn a_rest_keeps_the_floor_and_a_burst_landing_deeper_drains() {
        for display in [DELL, PANEL, LG] {
            let mut sim = Sim::new(display, 1, 250 * US as i64, 600 * US);
            sim.run(400);
            let extras = [1, 0, 1];
            sim.idle_extra = extras.to_vec();
            let bound = display.drawables() as usize + 2;
            for (rest, extra) in extras.into_iter().enumerate() {
                // The readings still out arrive, then the rest ends.
                sim.deliver(sim.now + 100 * MS);
                let (from, before) = (sim.readings.len(), sim.pacer.counts());
                sim.after_idle(1_900 * MS);
                sim.run(150);
                let late: Vec<i64> = sim.readings[from..].iter().map(|r| r.late).collect();
                let case = format!("display {} rest {rest}: {late:?}", display.id);
                assert_eq!(late[0], 1 + extra as i64, "{case}");
                let first = late.iter().position(|&late| late == 1).expect(&case);
                assert!(first <= bound, "{case}");
                assert!(late[first..].iter().all(|&late| late == 1), "{case}");
                let counts = sim.pacer.counts();
                assert_eq!(counts.skips - before.skips, extra, "{case}");
                assert_eq!(counts.probes, before.probes, "{case}");
                assert_eq!(counts.floor_changes, before.floor_changes, "{case}");
                assert_eq!(sim.pacer.floor(), Some(1), "{case}");
            }
            // A path that went a refresh deeper over the rest still
            // becomes the floor, by the floor-rise rule.
            sim.idle_extra.clear();
            sim.deliver(sim.now + 100 * MS);
            sim.deadline += display.period_ns;
            let (from, before) = (sim.readings.len(), sim.pacer.counts());
            sim.after_idle(1_900 * MS);
            sim.run(150);
            let readings = &sim.readings[from..];
            let case = format!("display {} deeper: {readings:?}", display.id);
            assert!(readings.iter().all(|reading| reading.late == 2), "{case}");
            let raised = readings.iter().position(|reading| reading.floor == 2);
            let raised = raised.expect(&case);
            // The rise waits for its check's frame, a reading and its
            // skip's queued frames after the third.
            assert!(raised <= 19, "{case}");
            assert!(readings[raised..].iter().all(|reading| reading.floor == 2));
            // One skip for the frame after the rest, three by the
            // floor-rise rule (the third with its check), and one for each
            // miss the reserve reads as its own (it restarts the rule's
            // run): never a skip on every reading.
            let reserve_misses = readings
                .iter()
                .filter(|reading| reading.landing == Landing::ReserveMiss)
                .count() as u64;
            let counts = sim.pacer.counts();
            let skipped = counts.skipped_targets - before.skipped_targets;
            assert_eq!(skipped, 4 + reserve_misses, "{case}");
            assert!(reserve_misses <= 2, "{case}");
            assert_eq!(counts.floor_rises, before.floor_rises + 1);
            assert_eq!(sim.pacer.floor(), Some(2));
        }
    }

    /// A floor kept across rests is kept again by each frame while they
    /// stay more than [`FLOOR_SPAN`] apart: lone frames on a path a refresh
    /// deeper change neither the floor nor the reserve's phase, and every
    /// skip they set is dropped. The next burst pays four skipped targets
    /// (its first frame's, then the floor-rise rule's three, the third with
    /// the rise's check), then the floor is the path's.
    #[test]
    fn a_floor_kept_over_lone_frames_holds_until_a_burst() {
        for display in [DELL, LG] {
            let mut sim = Sim::new(display, 1, 250 * US as i64, 600 * US);
            sim.run(400);
            sim.deliver(sim.now + 100 * MS);
            sim.deadline += display.period_ns;
            let before = sim.pacer.counts();
            for _ in 0..20 {
                sim.after_idle(1_500 * MS);
            }
            sim.deliver(sim.now + 100 * MS);
            let counts = sim.pacer.counts();
            let case = format!("display {}: {counts:?}", display.id);
            assert_eq!(sim.pacer.floor(), Some(1), "{case}");
            assert_eq!(counts.floor_changes, before.floor_changes, "{case}");
            assert_eq!(counts.floor_rises, before.floor_rises, "{case}");
            assert_eq!(counts.skips - before.skips, 20, "{case}");
            assert_eq!(
                counts.dropped_after_idle - before.dropped_after_idle,
                19,
                "{case}"
            );
            sim.deliver(sim.now + 1_400 * MS);
            sim.run(150);
            let after = sim.pacer.counts();
            let case = format!("display {}: {after:?}", display.id);
            assert_eq!(after.skipped_targets - counts.skipped_targets, 4, "{case}");
            assert_eq!(after.floor_rises, counts.floor_rises + 1, "{case}");
            assert_eq!(sim.pacer.floor(), Some(2), "{case}");
        }
    }

    /// F-775: a once-a-second frame (a clock's seconds) is a rest for the
    /// floor, on every display. 165 of the DELL's refreshes are 0.5 ms short
    /// of [`FLOOR_SPAN`], the panel's 120 are 40 ns short, the LG's 75 over:
    /// by the span's compare alone the DELL and the panel lost the burst's
    /// floor to the lone frames within seconds, and the LG kept it. Each
    /// frame is after idle, so each keeps it: lone frames on a path a
    /// refresh deeper change neither the floor nor the reserve's phase, and
    /// every skip they set is dropped.
    #[test]
    fn a_floor_kept_over_once_a_second_frames_holds_on_every_display() {
        for display in [DELL, PANEL, LG] {
            let mut sim = Sim::new(display, 1, 250 * US as i64, 600 * US);
            sim.run(400);
            sim.deliver(sim.now + 100 * MS);
            sim.deadline += display.period_ns;
            let before = sim.pacer.counts();
            let first = sim.now + 1_000 * MS;
            for second in 0..20 {
                let asked = first + second * 1_000 * MS;
                sim.after_idle(asked - sim.now);
            }
            sim.deliver(sim.now + 100 * MS);
            let counts = sim.pacer.counts();
            let case = format!("display {}: {counts:?}", display.id);
            assert_eq!(sim.pacer.floor(), Some(1), "{case}");
            assert_eq!(counts.floor_changes, before.floor_changes, "{case}");
            assert_eq!(counts.floor_rises, before.floor_rises, "{case}");
            assert_eq!(counts.skips - before.skips, 20, "{case}");
            assert_eq!(
                counts.dropped_after_idle - before.dropped_after_idle,
                19,
                "{case}"
            );
            // The positive control: each landed a refresh deeper.
            assert_eq!(sim.last_late(20), [2; 20], "{case}");
        }
    }

    /// F-781: a lone frame that lands below the path's lowest floor does
    /// not lower the floor unless a run of [`LONE_DROP_READINGS`] in a row
    /// over [`LONE_DROP_SPAN`] does: alone it says little of the path's
    /// depth (the DELL lands a frame after an empty target a refresh
    /// shallower now and then; here every other one, so no run reaches
    /// two). The positive control: some landed a refresh shallower.
    #[test]
    fn a_frame_after_idle_below_the_lowest_keeps_the_floor() {
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        sim.shallow = Some((1_000, 0));
        let before = sim.pacer.counts();
        for _ in 0..5 {
            sim.after_idle(300 * MS);
        }
        sim.deliver(sim.now + 100 * MS);
        let counts = sim.pacer.counts();
        let shallower = sim.last_late(5).iter().filter(|&&late| late == 1).count();
        assert!(shallower >= 2, "{:?} {counts:?}", sim.last_late(5));
        assert_eq!(sim.pacer.floor(), Some(2), "{counts:?}");
        assert_eq!(counts.floor_changes, before.floor_changes, "{counts:?}");
    }

    /// The first frame in flight of `sim`, as after idle: a lone frame's
    /// stand-in for [`Pacer::shallow_reading`].
    fn a_frame_after_idle(sim: &Sim) -> Unread {
        let mut frame = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .copied()
            .next()
            .expect("a frame in flight");
        frame.after_idle = true;
        frame
    }

    /// What [`lone_readings`] gives after each reading: the floor window's
    /// floor, and the lone run's highest level, count and first time (ms).
    type LoneRead = (i64, Option<(i64, u8, u64)>);

    /// Lone readings of `sim`'s first frame in flight, as after idle, each
    /// `(gap, late)`: presented `gap` after the one before (the first after
    /// the floor window's newest). After each, the window's floor and the
    /// lone run: its highest level, its count, and its first reading's time
    /// in ms after the window's newest before the first.
    fn lone_readings(sim: &mut Sim, readings: &[(u64, i64)]) -> Vec<LoneRead> {
        let frame = a_frame_after_idle(sim);
        let origin = sim.pacer.window.newest();
        let mut previous = origin;
        readings
            .iter()
            .map(|&(gap, late)| {
                let presented = previous + gap;
                let held =
                    sim.pacer
                        .shallow_reading(&frame, presented, Some(previous), late, false);
                assert!(!held);
                previous = presented;
                let run = sim
                    .pacer
                    .lone_below
                    .map(|(highest, count, first)| (highest, count, (first - origin) / MS));
                (sim.pacer.window.floor().expect("a floor"), run)
            })
            .collect()
    }

    /// The DELL's path at its lowest (2), its floor at it.
    fn dell_path_at_its_lowest() -> Sim {
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        sim
    }

    /// F-781 with [`LONE_DROP_READINGS`] over [`LONE_DROP_SPAN`]: lone
    /// frames below the path's lowest go to the floor at the lowest until a
    /// run has both, and its last lowers the floor to the highest level the
    /// run read, as a guard run does. A second apart, the fourth has
    /// neither (3 s, four readings) and the fifth both; two seconds apart,
    /// the span is met by the third, and the count alone holds it and the
    /// fourth. A lone reading at the lowest between them starts the count
    /// and the span again (then, 100 ms apart, five readings meet the count
    /// and not the span).
    #[test]
    fn a_lone_run_below_the_lowest_lowers_the_floor_on_its_count_and_span() {
        assert_eq!(
            (LONE_DROP_READINGS, LONE_DROP_SPAN),
            (5, Duration::from_millis(3_500))
        );
        let second = 1_000 * MS;
        let mut sim = dell_path_at_its_lowest();
        assert_eq!(
            lone_readings(
                &mut sim,
                &[
                    (second, 1),
                    (second, 0),
                    (second, 1),
                    (second, 0),
                    (second, 0)
                ]
            ),
            [
                (2, Some((1, 1, 1_000))),
                (2, Some((1, 2, 1_000))),
                (2, Some((1, 3, 1_000))),
                (2, Some((1, 4, 1_000))),
                (1, None),
            ],
            "a second apart"
        );
        let mut sim = dell_path_at_its_lowest();
        assert_eq!(
            lone_readings(&mut sim, &[(2 * second, 1); 5]),
            [
                (2, Some((1, 1, 2_000))),
                (2, Some((1, 2, 2_000))),
                (2, Some((1, 3, 2_000))),
                (2, Some((1, 4, 2_000))),
                (1, None),
            ],
            "two seconds apart"
        );
        let mut sim = dell_path_at_its_lowest();
        let mut readings = vec![(2 * second, 1); 3];
        readings.push((2 * second, 2));
        readings.extend([(100 * MS, 1); 5]);
        assert_eq!(
            lone_readings(&mut sim, &readings),
            [
                (2, Some((1, 1, 2_000))),
                (2, Some((1, 2, 2_000))),
                (2, Some((1, 3, 2_000))),
                (2, None),
                (2, Some((1, 1, 8_100))),
                (2, Some((1, 2, 8_100))),
                (2, Some((1, 3, 8_100))),
                (2, Some((1, 4, 8_100))),
                (2, Some((1, 5, 8_100))),
            ],
            "a reading at the lowest between"
        );
    }

    /// F-781's span at a 10 Hz ticker's cadence: the 35th lone reading in a
    /// row below the lowest, 3.4 s after the first, keeps the floor; the
    /// 36th, 3.5 s after it, lowers it.
    #[test]
    fn a_ten_hertz_lone_run_lowers_the_floor_on_its_thirty_sixth_reading() {
        let mut sim = dell_path_at_its_lowest();
        let read = lone_readings(&mut sim, &[(100 * MS, 1); 36]);
        for (count, &(floor, run)) in (1..).zip(&read[..35]) {
            assert_eq!((floor, run), (2, Some((1, count, 100))), "reading {count}");
        }
        assert_eq!(read[35], (1, None), "reading 36");
    }

    /// F-781 against a 10 Hz lone stream (a ticker) on the DELL's path at
    /// its lowest, the shallow landings in runs as the module's model has
    /// them (a quarter after an empty target, half after a shallow one):
    /// 3,000 lone frames lower the floor nowhere. The positive control:
    /// runs of [`LONE_DROP_READINGS`] came, which a bare count would have
    /// taken.
    #[test]
    fn a_ten_hertz_lone_stream_in_runs_lowers_the_floor_nowhere() {
        let mut sim = dell_path_at_its_lowest();
        sim.shallow = Some((250, 500));
        let before = sim.pacer.counts();
        let mut longest = 0;
        for frame in 0..3_000 {
            sim.after_idle(100 * MS);
            assert_eq!(sim.pacer.floor(), Some(2), "lone frame {frame}");
            longest = longest.max(sim.pacer.lone_below.map_or(0, |(_, count, _)| count));
        }
        sim.deliver(sim.now + 100 * MS);
        let counts = sim.pacer.counts();
        assert_eq!(
            (sim.pacer.floor(), sim.pacer.base),
            (Some(2), Some(2)),
            "{counts:?}"
        );
        assert_eq!(counts.floor_changes, before.floor_changes, "{counts:?}");
        assert!(
            u32::from(longest) >= LONE_DROP_READINGS,
            "the longest run below: {longest}"
        );
    }

    /// F-781's count starts again on a path change and on a display, mode
    /// or rate change, as the lowest it counts below does.
    #[test]
    fn a_path_or_display_change_starts_the_lone_count_again() {
        let mut sim = dell_path();
        sim.run(400);
        sim.pacer.lone_below = Some((1, 2, sim.now));
        let mut moved = sim.pacer.clone();
        moved.set_path(PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        });
        assert_eq!(moved.lone_below, None, "a path change");
        let mut followed = sim.pacer.clone();
        followed.follow(PANEL);
        assert_eq!(followed.lone_below, None, "a display change");
    }

    /// Lone frames, one a second, on the DELL's path at its lowest (2) under
    /// the Sim's model of the shallow landing (`first` per mille on a frame
    /// after an empty target, `next` after a shallow one), until the floor
    /// first goes below the lowest; `None`: not in 20,000.
    fn lone_frames_to_a_false_lowering(first: u64, next: u64, seed: u64) -> Option<u64> {
        let mut sim = dell_path();
        sim.seed = seed;
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        sim.shallow = Some((first, next));
        (1..=20_000).find(|_| {
            sim.after_idle(1_000 * MS);
            sim.pacer.floor() < Some(2)
        })
    }

    /// F-781's false rate in the Sim (rule 4): lone frames, a second apart
    /// (the span is met by the fifth), to a false lowering, the mean over 40
    /// seeds. With landings independent, a quarter shallow, five in a row
    /// take 1,364 on average (closed form; standard deviation 1,360, so 215
    /// over 40 seeds); in runs as the module's DELL model has them (a
    /// quarter, then half after a shallow one), 94 (deviation 90, 14 over
    /// 40). The bounds are about three of those either side. Printed with
    /// `--nocapture`.
    #[test]
    fn the_lone_counts_false_rate_in_the_sim() {
        for (first, next, low, high) in [(250, 250, 720, 2_010), (250, 500, 51, 137)] {
            let runs: Vec<u64> = (0..40u64)
                .map(|trial| {
                    let seed = 0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(trial + 1);
                    lone_frames_to_a_false_lowering(first, next, seed).expect("within 20,000")
                })
                .collect();
            let mean = runs.iter().sum::<u64>() / 40;
            println!("F-781 false rate ({first}, {next}): mean {mean} lone frames, {runs:?}");
            assert!((low..=high).contains(&mean), "({first}, {next}): {mean}");
        }
    }

    /// F-781 bounds a lone frame's level at the path's lowest, not at the
    /// floor kept: one that lands between the lowest and a kept floor above
    /// it lowers the floor to its landing (kept too deep, the floor would
    /// stamp the lone frames after it a refresh early).
    #[test]
    fn a_lone_frame_between_the_lowest_and_a_kept_floor_lowers_it() {
        let t = DELL.period_ns;
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        let frame = a_frame_after_idle(&sim);
        sim.pacer.base = Some(1);
        let previous = sim.pacer.window.newest();
        let presented = previous + (IDLE_GAP_PERIODS + 1) * t;
        let held = sim
            .pacer
            .shallow_reading(&frame, presented, Some(previous), 1, false);
        assert!(!held);
        assert_eq!(sim.pacer.window.floor(), Some(1));
    }

    /// F-781 against a lowest too deep and done (the independent read's
    /// probe A2): a false lowest of 3 with the path back at 2 and both
    /// rechecks blind (each met a one-refresh hold). The reserve has
    /// stepped the lead under the shallower path's need, so steady frames
    /// land at 3 and read nothing; a frame after idle, led cold, makes the
    /// shallower latch. Bursts after 600 ms rests (lone frames 1.1 s apart,
    /// so the count, not the span, holds them): each burst's lone first
    /// frame lands at 2, and the fifth in a row lowers the floor; the
    /// lowest follows, and every burst after it runs at 2. Those
    /// [`LONE_DROP_READINGS`] frames reach the glass a refresh before their
    /// stamps (rule 8), no other frame does. Kept at the lowest for good,
    /// the path stayed a refresh deep (+6.06 ms) for every frame after.
    #[test]
    fn a_path_back_under_a_done_lowest_is_read_by_lone_frames() {
        let t = DELL.period_ns;
        let mut sim =
            Sim::gpu_end(DELL, 2, 250 * US as i64, 1_300 * US, 500 * US).with_drawables(1_100 * US);
        while sim.now < BASE + 1_000 * MS {
            sim.run(1);
        }
        sim.depth = 3;
        sim.deadline += t;
        assert!(sim.run_until(20_000, |sim| {
            sim.pacer.base == Some(3) && sim.pacer.recheck == Some(Recheck::ARMED)
        }));
        let rebased = sim.now;
        while sim.now < rebased + 1_000 * MS {
            sim.run(1);
        }
        sim.depth = 2;
        sim.deadline -= t;
        for _ in 0..2 {
            to_the_recheck(&mut sim);
            sim.probe_holds.push_back((sim.pacer.counts().probes, 1));
            sim.run(1);
            sim.stop = Some(|pacer| !matches!(pacer.recheck, Some(Recheck::Running { .. })));
            sim.run(20);
            sim.stop = None;
            sim.stopped = false;
        }
        assert_eq!(
            (sim.pacer.recheck, sim.pacer.base, sim.pacer.floor()),
            (Some(Recheck::Done), Some(3), Some(3)),
            "both rechecks blind"
        );
        let steady = sim.now;
        while sim.now < steady + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!(sim.last_late(6), [3; 6], "steady frames read nothing");
        let from = sim.starts.len();
        let mut bases = Vec::new();
        for _ in 0..6 {
            sim.after_idle(600 * MS);
            let burst = sim.now;
            while sim.now < burst + 500 * MS {
                sim.run(1);
            }
            bases.push(sim.pacer.base);
        }
        assert_eq!(
            bases,
            [Some(3), Some(3), Some(3), Some(3), Some(2), Some(2)]
        );
        let early = (from..sim.starts.len())
            .filter(|&id| {
                sim.frame_glass[id].is_some_and(|glass| glass + t / 2 <= sim.starts[id].glass_ns)
            })
            .count();
        assert_eq!(
            early,
            usize::try_from(LONE_DROP_READINGS).expect("small"),
            "the run's lone frames"
        );
        let last = sim.starts.len() - 20;
        assert_eq!(sim.depths(last), [2; 20], "the path read");
    }

    /// F-775's reach: a stream of frames after idle but closer than
    /// [`IDLE_GAP_PERIODS`] refreshes (30 a second on the DELL) is no rest.
    /// On a path a refresh deeper the floor follows its readings once the
    /// burst's age out, as the reserve, which reads them, does.
    #[test]
    fn a_stream_after_idle_is_no_rest_for_the_floor() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        assert_eq!(sim.pacer.floor(), Some(1));
        sim.deliver(sim.now + 100 * MS);
        sim.deadline += t;
        let from = sim.starts.len();
        for _ in 0..60 {
            sim.after_idle(5 * t);
        }
        let gaps = sim.target_gaps(from);
        let edge = u64::from(DELL.drawables()) + 1;
        assert!(
            gaps.iter()
                .all(|&gap| gap > edge && gap <= IDLE_GAP_PERIODS),
            "{gaps:?}"
        );
        assert_eq!(sim.last_late(30), [2; 30]);
        assert_eq!(sim.pacer.floor(), Some(2));
    }

    /// F-775 and F-781 need a lowest floor: before the path has one (a
    /// display's first readings), a lone frame's reading goes to the floor
    /// as before. One that landed a refresh shallower ages out of
    /// [`FLOOR_SPAN`]; kept by a rest, it would be the floor for good.
    #[test]
    fn a_lone_frame_before_a_lowest_is_no_rest() {
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        let mut frame = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .copied()
            .next()
            .expect("a frame in flight");
        frame.after_idle = true;
        sim.pacer.base = None;
        sim.pacer.shallow = None;
        let first = sim.pacer.window.newest() + 1_000 * MS;
        sim.pacer.window.clear();
        sim.pacer.window.push(first, 1);
        let mut previous = first;
        for (second, late, floor) in [(1, 0, 0), (2, 1, 0), (3, 1, 1)] {
            let presented = first + second * 900 * MS;
            sim.pacer
                .shallow_reading(&frame, presented, Some(previous), late, false);
            assert_eq!(sim.pacer.window.floor(), Some(floor), "at {second}");
            previous = presented;
        }
    }

    /// F-781 with a guard run open: a lone frame below the lowest ends the
    /// run, as a frame after idle does (a dropped run), and its reading (the
    /// first lone one in a row below it) goes to the floor at the lowest,
    /// not its own level; held there, it opens a run of its own (F-806).
    #[test]
    fn a_lone_frame_ending_a_run_reads_at_the_lowest() {
        let t = DELL.period_ns;
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        let mut frame = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .copied()
            .next()
            .expect("a frame in flight");
        frame.after_idle = true;
        sim.pacer.shallow = Some((1, FLOOR_DROP_READINGS - 1));
        let dropped = sim.pacer.counts().shallow_dropped;
        let previous = sim.pacer.window.newest();
        let presented = previous + (IDLE_GAP_PERIODS + 1) * t;
        let held = sim
            .pacer
            .shallow_reading(&frame, presented, Some(previous), 1, false);
        assert!(!held);
        assert_eq!(
            sim.pacer.counts().shallow_dropped,
            dropped + 1,
            "the run ends"
        );
        assert_eq!(
            sim.pacer.shallow,
            Some((1, LONE_GUARD_READINGS - 1)),
            "the lone frame's opens"
        );
        assert_eq!(sim.pacer.window.floor(), Some(2));
    }

    /// The first frame in flight of `sim`, as a steady frame (not after
    /// idle).
    fn a_steady_frame(sim: &Sim) -> Unread {
        Unread {
            after_idle: false,
            ..a_frame_after_idle(sim)
        }
    }

    /// F-806: a lone frame held at the lowest opens the guard's run, so a
    /// burst's next frames below the lowest wait with it. On the DELL's
    /// path at its lowest (2), a lone reading at 1, then steady readings at
    /// 1: the second to the fourth are held (one held run counted, the
    /// floor kept), and the [`LONE_GUARD_READINGS`]th lowers the floor to 1.
    #[test]
    fn a_lone_frame_below_the_lowest_opens_the_guards_run() {
        assert_eq!(LONE_GUARD_READINGS, 5);
        let t = DELL.period_ns;
        let mut sim = dell_path_at_its_lowest();
        let (lone, steady) = (a_frame_after_idle(&sim), a_steady_frame(&sim));
        let held_before = sim.pacer.counts().shallow_held;
        let mut previous = sim.pacer.window.newest();
        let mut presented = previous + (IDLE_GAP_PERIODS + 1) * t;
        assert!(
            !sim.pacer
                .shallow_reading(&lone, presented, Some(previous), 1, false)
        );
        assert_eq!(
            (sim.pacer.shallow, sim.pacer.window.floor()),
            (Some((1, LONE_GUARD_READINGS - 1)), Some(2)),
            "the lone frame opens the run, at the lowest"
        );
        let mut held = Vec::new();
        for _ in 1..LONE_GUARD_READINGS {
            previous = presented;
            presented += t;
            held.push(
                sim.pacer
                    .shallow_reading(&steady, presented, Some(previous), 1, false),
            );
            assert!(sim.pacer.window.floor() <= Some(2));
        }
        assert_eq!(held, [true, true, true, false]);
        assert_eq!(
            (sim.pacer.shallow, sim.pacer.window.floor()),
            (None, Some(1)),
            "the fifth lowers the floor"
        );
        assert_eq!(sim.pacer.counts().shallow_held, held_before + 1);
    }

    /// F-806's run ends as the guard's does, on a reading at the lowest or
    /// above; one that held no reading yet ends quietly (no dropped run
    /// counted, a running recheck not read), one that held one is a dropped
    /// run (a running recheck read inconclusive).
    #[test]
    fn a_lone_frames_run_ends_on_a_reading_at_the_lowest() {
        let t = DELL.period_ns;
        let mut sim = dell_path_at_its_lowest();
        let (lone, steady) = (a_frame_after_idle(&sim), a_steady_frame(&sim));
        let counts = sim.pacer.counts();
        let mut previous = sim.pacer.window.newest();
        let mut read = |sim: &mut Sim, frame: &Unread, gap: u64, late: i64| {
            let presented = previous + gap;
            let held = sim
                .pacer
                .shallow_reading(frame, presented, Some(previous), late, false);
            previous = presented;
            held
        };
        let rest = (IDLE_GAP_PERIODS + 1) * t;
        let running = Some(Recheck::Running {
            tries: 0,
            once: false,
            fast: false,
        });
        sim.pacer.recheck = running;
        assert!(!read(&mut sim, &lone, rest, 1));
        assert!(!read(&mut sim, &steady, t, 2), "at the lowest: read");
        assert_eq!(sim.pacer.shallow, None);
        assert_eq!(
            (sim.pacer.counts().shallow_dropped, sim.pacer.recheck),
            (counts.shallow_dropped, running),
            "held nothing: quiet"
        );
        assert!(!read(&mut sim, &lone, rest, 1));
        assert!(read(&mut sim, &steady, t, 1), "below: held");
        assert!(!read(&mut sim, &steady, t, 2));
        assert_eq!(sim.pacer.shallow, None);
        assert_eq!(
            (sim.pacer.counts().shallow_dropped, sim.pacer.recheck),
            (
                counts.shallow_dropped + 1,
                Some(Recheck::Armed {
                    tries: 1,
                    once: false,
                    fast: false
                })
            ),
            "held one: dropped"
        );
        assert_eq!(sim.pacer.window.floor(), Some(2));
    }

    /// F-806 opens no run on a lone run's last reading, which lowers the
    /// floor itself (F-781): lone readings a second apart at 1 under the
    /// lowest 2 each open a run (the next one ends it quietly), and the
    /// fifth lowers the floor and opens none.
    #[test]
    fn a_lone_runs_last_reading_opens_no_run() {
        let mut sim = dell_path_at_its_lowest();
        let lone = a_frame_after_idle(&sim);
        let counts = sim.pacer.counts();
        let mut previous = sim.pacer.window.newest();
        let mut runs = Vec::new();
        for _ in 0..LONE_DROP_READINGS {
            let presented = previous + 1_000 * MS;
            assert!(
                !sim.pacer
                    .shallow_reading(&lone, presented, Some(previous), 1, false)
            );
            previous = presented;
            runs.push((sim.pacer.shallow, sim.pacer.window.floor()));
        }
        let open = (Some((1, LONE_GUARD_READINGS - 1)), Some(2));
        assert_eq!(runs, [open, open, open, open, (None, Some(1))]);
        assert_eq!(sim.pacer.counts().shallow_dropped, counts.shallow_dropped);
    }

    /// F-806 in the Sim: on the DELL's path at its lowest (2), bursts whose
    /// frames all land a refresh shallow. A burst of four (its lone frame
    /// and three after it) keeps the floor and the lowest; before F-806 its
    /// second frame lowered both at once. The positive control: a burst of
    /// [`LONE_GUARD_READINGS`] lowers them on its last.
    #[test]
    fn a_bursts_second_frame_below_the_lowest_waits_with_its_lone_frame() {
        let short = usize::try_from(LONE_GUARD_READINGS - 1).expect("small");
        for (frames, lowered) in [(short, false), (short + 1, true)] {
            let mut sim = dell_path_at_its_lowest();
            sim.deliver(sim.now + 1_000 * MS);
            sim.shallow_until = u64::MAX;
            let from = sim.starts.len();
            sim.after_idle(1_000 * MS);
            sim.run(u64::try_from(frames - 1).expect("small"));
            sim.deliver(sim.now + 100 * MS);
            assert_eq!(sim.starts.len() - from, frames);
            assert!(
                sim.readings[sim.readings.len() - frames..]
                    .iter()
                    .all(|reading| reading.late == 1),
                "every frame shallow: {:?}",
                sim.last_late(frames)
            );
            let floor = if lowered { 1 } else { 2 };
            assert_eq!(
                (sim.pacer.floor(), sim.pacer.base),
                (Some(floor), Some(floor)),
                "a burst of {frames}"
            );
        }
    }

    /// The DELL's path at its lowest (2), lowered falsely to 1 by a lone
    /// run (every frame landing a refresh shallow while it ran, a second
    /// apart): the floor and the lowest at 1, not yet confirmed, the lowest
    /// before (2) kept (F-805). The shallow landings stop.
    fn a_false_lowest() -> Sim {
        let mut sim = dell_path_at_its_lowest();
        sim.shallow = Some((1_000, 1_000));
        for _ in 0..LONE_DROP_READINGS + 2 {
            sim.after_idle(1_000 * MS);
            sim.deliver(sim.now + 100 * MS);
            if sim.pacer.floor() == Some(1) {
                break;
            }
        }
        sim.shallow = None;
        sim.shallow_run = false;
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        assert!(
            matches!(sim.pacer.lowered_from, Some((2, _, 0))),
            "{:?}",
            sim.pacer.lowered_from
        );
        sim
    }

    /// F-805: a lone reading at or deeper than the lowest before a lowering
    /// not yet confirmed brings that lowest back, and the floor with it.
    /// After a false lowest of 1 (the path at 2), the next burst's lone
    /// frame lands at 2: the lowest and the floor are 2 again (one
    /// restore), and no reading of three 300 ms bursts lands above the
    /// floor. Before, each lone frame's rest kept the false floor, and
    /// bursts shorter than [`FLOOR_SPAN`] never aged it out.
    #[test]
    fn a_lone_reading_at_the_lowest_before_brings_it_back() {
        let mut sim = a_false_lowest();
        let restores = sim.pacer.counts().lowest_restores;
        let from = sim.readings.len();
        for burst in 0..3 {
            sim.after_idle(600 * MS);
            let start = sim.now;
            while sim.now < start + 300 * MS {
                sim.run(1);
            }
            assert_eq!(
                (sim.pacer.floor(), sim.pacer.base),
                (Some(2), Some(2)),
                "burst {burst}"
            );
        }
        sim.deliver(sim.now + 100 * MS);
        assert_eq!(sim.pacer.counts().lowest_restores, restores + 1);
        assert_eq!(sim.pacer.lowered_from, None);
        let late: Vec<(i64, i64)> = sim.readings[from..]
            .iter()
            .map(|reading| (reading.late, reading.floor))
            .filter(|&(late, floor)| late > floor)
            .collect();
        assert_eq!(late, [], "no reading above the floor");
    }

    /// F-805: a lone reading at the new lowest is no evidence against it:
    /// after a false lowest of 1, a lone frame landing at 1 brings nothing
    /// back.
    #[test]
    fn a_lone_reading_at_the_new_lowest_brings_nothing_back() {
        let mut sim = a_false_lowest();
        let restores = sim.pacer.counts().lowest_restores;
        sim.shallow_until = u64::MAX;
        sim.after_idle(1_000 * MS);
        sim.deliver(sim.now + 100 * MS);
        assert_eq!(sim.last_late(1), [1]);
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        assert!(matches!(sim.pacer.lowered_from, Some((2, ..))));
        assert_eq!(sim.pacer.counts().lowest_restores, restores);
    }

    /// F-805: a lone reading deeper than the lowest before a lowering not
    /// yet confirmed brings that lowest back too. After a false lowest of 1
    /// (the path at 2), a lone frame a short rest on lands at 3: the
    /// lowest is 2 again, and the floor 2 (the false floor's readings gone
    /// from its window, the lone frame's kept). The recheck's wait, the
    /// lone run and the ladder start again.
    #[test]
    fn a_lone_reading_deeper_than_the_lowest_before_brings_it_back() {
        let mut sim = a_false_lowest();
        sim.after_idle(1_000 * MS);
        let lone = a_frame_after_idle(&sim);
        let previous = sim.pacer.window.newest();
        let presented = previous + (IDLE_GAP_PERIODS + 1) * DELL.period_ns;
        sim.pacer.recheck_at = Some(presented);
        sim.pacer.lone_below = Some((1, 1, previous));
        sim.pacer.probe_at = Some(presented);
        sim.pacer.probe_gap_ns = 2 * PROBE_FIRST_GAP_NS;
        let restores = sim.pacer.counts().lowest_restores;
        assert!(
            !sim.pacer
                .shallow_reading(&lone, presented, Some(previous), 3, false)
        );
        assert_eq!(
            (sim.pacer.base, sim.pacer.floor(), sim.pacer.lowered_from),
            (Some(2), Some(2), None)
        );
        assert_eq!(sim.pacer.counts().lowest_restores, restores + 1);
        assert_eq!(
            (
                sim.pacer.recheck_at,
                sim.pacer.lone_below,
                sim.pacer.probe_at,
                sim.pacer.probe_gap_ns
            ),
            (None, None, None, PROBE_FIRST_GAP_NS)
        );
    }

    /// F-805: a false lowest whose floor ages out leaves the floor above
    /// it, and the ladder's re-base settles it. On the DELL's path at its
    /// lowest (2), the lowest set to 1 by hand as a lowering not yet
    /// confirmed (the lowest before, 2, kept), the floor window still at
    /// 2: the ladder probes 2, changes nothing and re-bases the lowest to
    /// 2, with its recheck armed afresh. Nothing is left provisional, so
    /// fifty steady frames at 2 after it confirm nothing and bring nothing
    /// back.
    #[test]
    fn a_rebase_settles_a_lowest_not_yet_confirmed() {
        let mut sim = dell_path_at_its_lowest();
        let counts = sim.pacer.counts();
        sim.pacer.base = Some(1);
        sim.pacer.lowered_from = Some((2, sim.pacer.recheck, 0));
        assert!(
            sim.run_until(1_000, |sim| sim.pacer.counts().rebases > counts.rebases),
            "{:?}",
            sim.pacer.counts()
        );
        assert_eq!(
            (sim.pacer.base, sim.pacer.lowered_from, sim.pacer.recheck),
            (Some(2), None, Some(Recheck::ARMED))
        );
        sim.run(50);
        let after = sim.pacer.counts();
        assert_eq!(
            (sim.pacer.base, after.lowest_confirms, after.lowest_restores),
            (Some(2), counts.lowest_confirms, counts.lowest_restores)
        );
    }

    /// F-805: a rise of the floor refutes a lowest not yet confirmed, and
    /// the lowest before comes back with the rise, whether the rise's check
    /// landed as deep or the rise needed none (a fixed lead, rule 4). On
    /// the DELL's call-lead path at 1, the floor and the lowest set to 0 by
    /// hand, the lowest before (1) kept with a recheck running (the
    /// reserve's leads kept, so the path's late frames read as the
    /// display's): the floor rises to 1, the lowest is 1 again, and the
    /// recheck is armed again, as a path change leaves one (the frames it
    /// read are gone).
    #[test]
    fn a_rise_brings_back_the_lowest_before() {
        let running = Recheck::Running {
            tries: 2,
            once: true,
            fast: false,
        };
        for fixed in [false, true] {
            let mut sim = dell(600 * US);
            if fixed {
                sim.pacer.set_fixed_lead(Some(signed_ms(1)));
            }
            sim.run(400);
            assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
            sim.pacer.base = Some(0);
            sim.pacer.lowered_from = Some((1, Some(running), 0));
            sim.pacer.window.clear();
            sim.pacer.window.push(sim.now, 0);
            let counts = sim.pacer.counts();
            sim.run(100);
            let after = sim.pacer.counts();
            assert_eq!(
                (sim.pacer.floor(), sim.pacer.base, sim.pacer.lowered_from),
                (Some(1), Some(1), None),
                "fixed {fixed}: {after:?}"
            );
            assert_eq!(
                after.lowest_restores,
                counts.lowest_restores + 1,
                "fixed {fixed}"
            );
            assert_eq!(
                (
                    after.floor_rises - counts.floor_rises,
                    after.rise_checks_deep - counts.rise_checks_deep
                ),
                (1, u64::from(!fixed)),
                "fixed {fixed}: {after:?}"
            );
            assert_eq!(
                sim.pacer.recheck,
                Some(Recheck::Armed {
                    tries: 3,
                    once: true,
                    fast: false
                }),
                "fixed {fixed}"
            );
        }
    }

    /// F-805: the recheck a lowest brought back takes, from where it
    /// stood: one done, or none (a lowest the ladder did not set), is armed
    /// for one ([`Recheck::ONCE`]); one armed stays; one running is armed
    /// again, as it was.
    #[test]
    fn a_lowest_brought_back_takes_its_recheck_armed() {
        let armed = Recheck::Armed {
            tries: 1,
            once: true,
            fast: false,
        };
        let running = Recheck::Running {
            tries: 1,
            once: false,
            fast: false,
        };
        for (stood, back) in [
            (None, Recheck::ONCE),
            (Some(Recheck::Done), Recheck::ONCE),
            (Some(Recheck::ARMED), Recheck::ARMED),
            (Some(armed), armed),
            (
                Some(running),
                Recheck::Armed {
                    tries: 2,
                    once: false,
                    fast: false,
                },
            ),
            // A full-screen one (F-1078) comes back as one the ladder set,
            // at the wait it stood at (stepped once if it was running), never
            // under RECHECK_FIRST_GAP: 8 s armed stays 8 s, 2 s running
            // becomes 4 s, 4 s running becomes 8 s, and RECHECK_DOUBLINGS caps
            // at 64 s.
            (
                Some(Recheck::Armed {
                    tries: 3,
                    once: true,
                    fast: true,
                }),
                Recheck::Armed {
                    tries: 1,
                    once: true,
                    fast: false,
                },
            ),
            (
                Some(Recheck::Running {
                    tries: 1,
                    once: false,
                    fast: true,
                }),
                Recheck::Armed {
                    tries: 0,
                    once: false,
                    fast: false,
                },
            ),
            (
                Some(Recheck::Running {
                    tries: 2,
                    once: false,
                    fast: true,
                }),
                Recheck::Armed {
                    tries: 1,
                    once: false,
                    fast: false,
                },
            ),
            (
                Some(Recheck::Running {
                    tries: RECHECK_DOUBLINGS,
                    once: false,
                    fast: false,
                }),
                Recheck::Armed {
                    tries: RECHECK_DOUBLINGS,
                    once: false,
                    fast: false,
                },
            ),
        ] {
            let mut sim = dell_path_at_its_lowest();
            let restores = sim.pacer.counts().lowest_restores;
            sim.pacer.base = Some(1);
            sim.pacer.lowered_from = Some((2, stood, 0));
            sim.pacer.restore_lowest();
            assert_eq!(
                (sim.pacer.base, sim.pacer.lowered_from, sim.pacer.recheck),
                (Some(2), None, Some(back)),
                "{stood:?}"
            );
            assert_eq!(sim.pacer.counts().lowest_restores, restores + 1);
        }
    }

    /// F-805 council: a rise can refute a real lowering, and the recheck
    /// the lowest brought back takes finds the path. The DELL's path a
    /// refresh deeper until the ladder re-bases its lowest at 2, then back
    /// at 1, its frames queued a refresh behind each other, the recheck
    /// done. A probe drains the queue and the lowest comes down to 1, not
    /// yet confirmed; then the display holds four frames in turn, each the
    /// first after a skip, and the floor rises, bringing back the lowest
    /// before (2), its recheck armed for one. Until it runs the path's
    /// frames stay a refresh deep; it finds the path at 1
    /// [`RECHECK_FIRST_GAP`] on, and the floor follows. Before, with no
    /// recheck to come, they stayed there (1315 of 1317 readings over 8 s).
    /// A false lowering (the path at 2, the floor and the lowest set to 1
    /// by hand, its recheck done) costs one recheck: it reads the path
    /// unchanged, and it is done.
    #[test]
    fn a_lowest_brought_back_over_a_lowering_is_rechecked_once() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += t;
        assert!(sim.run_until(2_000, |sim| sim.pacer.counts().rebases >= 1));
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        sim.run(50);
        sim.deadline -= t;
        sim.run(20);
        assert_eq!(sim.last_late(5), [2; 5], "queued a refresh deep");
        sim.pacer.recheck = Some(Recheck::Done);
        sim.pacer.recheck_at = None;
        sim.pacer.probe();
        assert!(sim.run_until(60, |sim| sim.pacer.base == Some(1)));
        assert_eq!(sim.pacer.lowered_from, Some((2, Some(Recheck::Done), 0)));
        let counts = sim.pacer.counts();
        sim.holds = (0..4).map(|held| (counts.skips + held, 1)).collect();
        assert!(sim.run_until(100, |sim| {
            sim.pacer.counts().lowest_restores > counts.lowest_restores
        }));
        let restored = sim.now;
        assert_eq!(
            (sim.pacer.floor(), sim.pacer.base, sim.pacer.lowered_from),
            (Some(2), Some(2), None)
        );
        assert_eq!(sim.pacer.recheck, Some(Recheck::ONCE));
        while sim.now < restored + RECHECK_FIRST_GAP_NS - 200 * MS {
            sim.run(1);
        }
        assert_eq!(sim.pacer.floor(), Some(2), "a refresh deep until it");
        while sim.now < restored + RECHECK_FIRST_GAP_NS + 300 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        assert!(sim.last_late(20).iter().all(|&late| late == 1));
        assert_eq!(sim.pacer.counts().rechecks, counts.rechecks + 1);

        let mut sim = dell_path_at_its_lowest();
        sim.pacer.base = Some(1);
        sim.pacer.window.clear();
        sim.pacer.window.push(sim.now, 1);
        sim.pacer.confirm_at = None;
        sim.pacer.lowered_from = Some((2, Some(Recheck::Done), 0));
        let counts = sim.pacer.counts();
        assert!(sim.run_until(400, |sim| {
            sim.pacer.counts().lowest_restores > counts.lowest_restores
        }));
        let restored = sim.now;
        assert_eq!(
            (sim.pacer.floor(), sim.pacer.base, sim.pacer.recheck),
            (Some(2), Some(2), Some(Recheck::ONCE))
        );
        while sim.now < restored + 3 * RECHECK_FIRST_GAP_NS {
            sim.run(1);
        }
        let after = sim.pacer.counts();
        assert_eq!(
            (sim.pacer.floor(), sim.pacer.base, sim.pacer.recheck),
            (Some(2), Some(2), Some(Recheck::Done)),
            "{after:?}"
        );
        assert_eq!(after.rechecks, counts.rechecks + 1, "{after:?}");
    }

    /// F-805's confirmation (rule 4): [`LOWEST_CONFIRM_READINGS`] steady
    /// readings in a row at a lowest a reading lowered confirm it, each
    /// judged, clean, at the floor at the new lowest, and not the first
    /// judged after a skip or probe. A frame after idle, or a reading the
    /// guard holds, neither counts nor ends the count; the first after a
    /// skip, a miss of ours at the floor, a recheck's frame (led deep), a
    /// reading at a floor above the new lowest, and a late reading start it
    /// again. A rise check kept at the new floor (its frame the first after
    /// the rise's skip) confirms nothing. A second lowering keeps the
    /// first's lowest, with its recheck, and starts the count again.
    #[test]
    fn a_lowered_lowest_is_confirmed_by_eight_steady_readings() {
        assert_eq!(LOWEST_CONFIRM_READINGS, 8);
        let mut sim = dell_path_at_its_lowest();
        let (steady, lone) = (a_steady_frame(&sim), a_frame_after_idle(&sim));
        let at = sim.now;
        sim.pacer.base = Some(1);
        sim.pacer.window.clear();
        sim.pacer.window.push(at, 1);
        sim.pacer.recheck = None;
        sim.pacer.confirm_at = None;
        sim.pacer.lowered_from = Some((2, Some(Recheck::Done), 0));
        let confirms = sim.pacer.counts().lowest_confirms;
        // One judged reading, against the floor 1: the count after it.
        let judge = |sim: &mut Sim,
                     frame: &Unread,
                     late: i64,
                     landing: Landing,
                     first: bool,
                     check: Option<RiseCheck>| {
            sim.pacer.skip_due = 0;
            sim.pacer.judge_from = first.then_some(frame.target_ns);
            sim.pacer.judge(frame, late, 1, landing, at, check, false);
            sim.pacer.lowered_from.map(|(.., count)| count)
        };
        let clean = |sim: &mut Sim| judge(sim, &steady, 1, Landing::Clean, false, None);
        for count in 1..LOWEST_CONFIRM_READINGS {
            assert_eq!(clean(&mut sim), Some(count));
        }
        assert_eq!(
            judge(&mut sim, &lone, 1, Landing::Clean, false, None),
            Some(7),
            "a frame after idle"
        );
        sim.pacer.judge(&steady, 0, 1, Landing::Off, at, None, true);
        assert_eq!(
            sim.pacer.lowered_from.map(|(.., count)| count),
            Some(7),
            "a held reading"
        );
        assert_eq!(
            judge(&mut sim, &steady, 1, Landing::Clean, true, None),
            Some(0),
            "the first after a skip"
        );
        clean(&mut sim);
        assert_eq!(
            judge(&mut sim, &steady, 1, Landing::CostMiss, false, None),
            Some(0),
            "a miss of ours"
        );
        clean(&mut sim);
        let recheck_led = Unread {
            lead: Lead {
                measure: Some(Measure::Recheck),
                ..steady.lead
            },
            ..steady
        };
        assert_eq!(
            judge(&mut sim, &recheck_led, 1, Landing::Clean, false, None),
            Some(0),
            "a recheck's frame"
        );
        clean(&mut sim);
        sim.pacer
            .judge(&steady, 2, 2, Landing::Clean, at, None, false);
        assert_eq!(
            sim.pacer.lowered_from.map(|(.., count)| count),
            Some(0),
            "at a floor above the new lowest"
        );
        clean(&mut sim);
        assert_eq!(
            judge(&mut sim, &steady, 2, Landing::CompositorMiss, false, None),
            Some(0),
            "a late reading"
        );
        sim.pacer.rise = None;
        for _ in 1..LOWEST_CONFIRM_READINGS {
            clean(&mut sim);
        }
        let kept = RiseCheck {
            level: 2,
            step_from_ns: Some(signed_us(300)),
            floor: 1,
            planned: true,
            left: false,
        };
        let kept_before = sim.pacer.counts().rise_checks_kept;
        assert_eq!(
            judge(&mut sim, &steady, 1, Landing::Clean, true, Some(kept)),
            Some(0),
            "a kept check confirms nothing"
        );
        assert_eq!(sim.pacer.counts().rise_checks_kept, kept_before + 1, "kept");
        sim.pacer.suspect = None;
        for _ in 0..3 {
            clean(&mut sim);
        }
        sim.pacer.at_floor(0, at, true);
        assert_eq!(
            (sim.pacer.base, sim.pacer.lowered_from),
            (Some(0), Some((2, Some(Recheck::Done), 0))),
            "a second lowering"
        );
        sim.pacer.base = Some(1);
        for _ in 1..LOWEST_CONFIRM_READINGS {
            clean(&mut sim);
        }
        assert_eq!(clean(&mut sim), None, "the eighth confirms");
        assert_eq!(sim.pacer.base, Some(1));
        assert_eq!(sim.pacer.counts().lowest_confirms, confirms + 1);
    }

    /// F-805 across a path change: a lowest not yet confirmed is not kept
    /// for its path, the one before it is, its recheck brought back
    /// (F-829). Back on the path, the lowest is 2, nothing is provisional,
    /// and a display change drops the provisional state with the lowest.
    #[test]
    fn a_path_change_keeps_the_lowest_before_a_lowering() {
        let sim = a_false_lowest();
        let (_, recheck, _) = sim.pacer.lowered_from.expect("provisional");
        let mut moved = sim.pacer.clone();
        moved.set_path(PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        });
        assert_eq!(moved.lowered_from, None);
        moved.set_path(PacePath::WINDOWED);
        assert_eq!(
            (moved.base, moved.recheck, moved.lowered_from),
            (Some(2), Some(Recheck::brought_back(recheck)), None),
            "back on the path"
        );
        let mut followed = sim.pacer.clone();
        followed.follow(PANEL);
        assert_eq!((followed.base, followed.lowered_from), (None, None));
    }

    /// F-829: the recheck a path keeps with the lowest before a lowering
    /// not yet confirmed is brought back as a restore brings it, from
    /// where it stood: one done, or none, armed for one; one armed stays;
    /// one running is armed again. A lowest confirmed keeps its recheck as
    /// it stood (a path change re-arms nothing). Left mid-drain, the path
    /// keeps no lowest, even one it kept before.
    #[test]
    fn a_path_change_brings_back_the_recheck_of_the_lowest_before_a_lowering() {
        let full_screen = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        let armed = Recheck::Armed {
            tries: 1,
            once: true,
            fast: false,
        };
        let running = Recheck::Running {
            tries: 1,
            once: false,
            fast: false,
        };
        for (stood, back) in [
            (None, Recheck::ONCE),
            (Some(Recheck::Done), Recheck::ONCE),
            (Some(Recheck::ARMED), Recheck::ARMED),
            (Some(armed), armed),
            (
                Some(running),
                Recheck::Armed {
                    tries: 1,
                    once: false,
                    fast: false,
                },
            ),
            // A full-screen one (F-1078) comes back as one the ladder set,
            // at the wait it stood at, never under RECHECK_FIRST_GAP: 8 s
            // stays 8 s, 2 s becomes 4 s.
            (
                Some(Recheck::Armed {
                    tries: 3,
                    once: true,
                    fast: true,
                }),
                Recheck::Armed {
                    tries: 1,
                    once: true,
                    fast: false,
                },
            ),
            (
                Some(Recheck::Running {
                    tries: 1,
                    once: false,
                    fast: true,
                }),
                Recheck::Armed {
                    tries: 0,
                    once: false,
                    fast: false,
                },
            ),
        ] {
            let mut sim = dell_path_at_its_lowest();
            sim.pacer.base = Some(1);
            sim.pacer.lowered_from = Some((2, stood, 0));
            sim.pacer.set_path(full_screen);
            sim.pacer.set_path(PacePath::WINDOWED);
            assert_eq!(
                (sim.pacer.base, sim.pacer.recheck, sim.pacer.lowered_from),
                (Some(2), Some(back), None),
                "{stood:?}"
            );
        }
        let mut sim = dell_path_at_its_lowest();
        sim.pacer.recheck = Some(Recheck::Done);
        sim.pacer.set_path(full_screen);
        sim.pacer.set_path(PacePath::WINDOWED);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(2), Some(Recheck::Done)),
            "a lowest confirmed"
        );
        // Settled is read from the recheck as it stood: a startup lowest
        // (none) left with a skip draining is not kept (F-708 mid-drain).
        let mut sim = dell_path_at_its_lowest();
        sim.pacer.base = Some(1);
        sim.pacer.lowered_from = Some((2, None, 0));
        sim.pacer.skip_due = 1;
        sim.pacer.set_path(full_screen);
        sim.pacer.set_path(PacePath::WINDOWED);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck, sim.pacer.lowered_from),
            (None, None, None),
            "left mid-drain"
        );
        // The same after a round trip at that lowest: the slot the path
        // kept then (the lowest before the lowering, no recheck) is
        // forgotten, not brought back with no recheck to drain a queue.
        let mut sim = dell_path_at_its_lowest();
        sim.pacer.set_path(full_screen);
        sim.pacer.set_path(PacePath::WINDOWED);
        assert_eq!((sim.pacer.base, sim.pacer.recheck), (Some(2), None), "kept");
        sim.pacer.base = Some(1);
        sim.pacer.lowered_from = Some((2, None, 0));
        sim.pacer.skip_due = 1;
        sim.pacer.set_path(full_screen);
        sim.pacer.set_path(PacePath::WINDOWED);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck, sim.pacer.lowered_from),
            (None, None, None),
            "left mid-drain after a round trip"
        );
    }

    /// F-829: a real lowering a path change cuts off comes back with the lowest
    /// before it, and the recheck it brings back finds the path. The DELL's
    /// path re-based at 2, then back at 1, its frames queued a refresh deep,
    /// the recheck done; a probe drains the queue and the lowest comes down to
    /// 1, not yet confirmed. The window goes full screen and back: the windowed
    /// path takes back the lowest 2, its recheck armed for one, and the display
    /// holds the first frame back on it, so the path's frames queue a refresh
    /// deep at that lowest. They stay there until the recheck runs,
    /// [`RECHECK_FIRST_GAP`] on, and it finds the path at 1. Before, with the
    /// recheck kept done, nothing drained them until a pause.
    #[test]
    fn a_real_lowering_cut_off_by_a_path_change_is_rechecked_once() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += t;
        assert!(sim.run_until(2_000, |sim| sim.pacer.counts().rebases >= 1));
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        sim.run(50);
        sim.deadline -= t;
        sim.run(20);
        assert_eq!(sim.last_late(5), [2; 5], "queued a refresh deep");
        sim.pacer.recheck = Some(Recheck::Done);
        sim.pacer.recheck_at = None;
        sim.pacer.probe();
        assert!(sim.run_until(60, |sim| sim.pacer.base == Some(1)));
        assert_eq!(sim.pacer.lowered_from, Some((2, Some(Recheck::Done), 0)));
        sim.pacer.set_path(PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        });
        sim.run(30);
        sim.pacer.set_path(PacePath::WINDOWED);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck, sim.pacer.lowered_from),
            (Some(2), Some(Recheck::ONCE), None),
            "back on the path"
        );
        let counts = sim.pacer.counts();
        sim.holds.push_back((counts.skips, 1));
        let back = sim.now;
        sim.run(40);
        assert_eq!(sim.last_late(20), [2; 20], "queued a refresh deep");
        assert_eq!(sim.pacer.floor(), Some(2));
        while sim.now < back + RECHECK_FIRST_GAP_NS - 200 * MS {
            sim.run(1);
        }
        assert_eq!(sim.pacer.floor(), Some(2), "a refresh deep until it");
        while sim.now < back + RECHECK_FIRST_GAP_NS + 500 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        assert!(sim.last_late(20).iter().all(|&late| late == 1));
        assert_eq!(sim.pacer.counts().rechecks, counts.rechecks + 1);
    }

    /// F-831: the one recheck a false lowering's lowest brings back, under the
    /// DELL's shallow landings as the Sim models them (a quarter of the frames
    /// after an empty target land a refresh shallow, half of those right after
    /// a shallow one), over 40 seeds, 64 s each. The recheck's own skip leaves
    /// an empty target, so its verdict frame can land shallow: it then reads
    /// inconclusive (armed again at a doubled wait) or lowers the lowest again,
    /// for a rise to refute. Every seed ends at the path's lowest with the
    /// recheck done and nothing provisional, after at most four rechecks (a
    /// guard on what was measured, not a bound: a recheck that lowers again
    /// comes back at the same wait, so the doubling alone does not bound it);
    /// at most 3 seeds lower again, and the floor stands at 1 for under 0.1 %
    /// of the readings. The positive control: some seed takes a second recheck.
    /// On writing: one recheck in 29 seeds, two in 10, three in 1; 2 seeds
    /// lowered again, at 1 for 46 and 67 of about 10,560 readings. Printed with
    /// `--nocapture`.
    #[test]
    fn the_one_recheck_under_the_dells_shallow_landing() {
        let (mut seconds, mut lowered_again, mut at_one_all, mut readings_all) = (0, 0, 0, 0);
        for trial in 0..40u64 {
            let mut sim = dell_path();
            sim.seed = 0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(trial + 1);
            while sim.now < BASE + 2_000 * MS {
                sim.run(1);
            }
            assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
            sim.pacer.base = Some(1);
            sim.pacer.window.clear();
            sim.pacer.window.push(sim.now, 1);
            sim.pacer.confirm_at = None;
            sim.pacer.lowered_from = Some((2, Some(Recheck::Done), 0));
            let counts = sim.pacer.counts();
            assert!(sim.run_until(400, |sim| {
                sim.pacer.counts().lowest_restores > counts.lowest_restores
            }));
            assert_eq!(sim.pacer.recheck, Some(Recheck::ONCE));
            sim.shallow = Some((250, 500));
            let restored = sim.now;
            let (mut readings, mut at_one) = (0u64, 0u64);
            while sim.now < restored + 16 * RECHECK_FIRST_GAP_NS {
                sim.run(1);
                readings += 1;
                at_one += u64::from(sim.pacer.floor() == Some(1));
            }
            let after = sim.pacer.counts();
            let rechecks = after.rechecks - counts.rechecks;
            let lowest_restores = after.lowest_restores - counts.lowest_restores;
            println!(
                "F-831 seed {trial}: rechecks {rechecks}, restores {lowest_restores}, at floor 1 {at_one} of {readings}"
            );
            assert_eq!(
                (
                    sim.pacer.floor(),
                    sim.pacer.base,
                    sim.pacer.recheck,
                    sim.pacer.lowered_from
                ),
                (Some(2), Some(2), Some(Recheck::Done), None),
                "seed {trial}: {after:?}"
            );
            assert!(
                (1..=4).contains(&rechecks),
                "seed {trial}: {rechecks} rechecks"
            );
            seconds += u32::from(rechecks >= 2);
            lowered_again += u32::from(lowest_restores >= 2);
            at_one_all += at_one;
            readings_all += readings;
        }
        assert!(seconds >= 1, "no seed read a second recheck");
        assert!(lowered_again <= 3, "{lowered_again} seeds lowered again");
        assert!(
            at_one_all * 1000 < readings_all,
            "at floor 1 for {at_one_all} of {readings_all} readings"
        );
    }

    /// F-805: the reserve keeps its reference when the floor goes below
    /// the lowest trusted before the reading, not when the lowest moves: a
    /// queued frame's reading below the lowest (no run open, so the floor
    /// takes it, and judged by nothing, so the lowest stays) lowers the
    /// floor, and the reserve keeps the reference read before it.
    #[test]
    fn a_queued_reading_below_the_lowest_keeps_the_reserves_reference() {
        let mut sim = dell_path_at_its_lowest();
        let frame = a_steady_frame(&sim);
        sim.pacer.judge_from = Some(frame.target_ns + 1);
        let reading = sim
            .pacer
            .on_reading(frame.id, Some(frame.target_ns + DELL.period_ns))
            .expect("a reading");
        assert_eq!((reading.late, reading.floor), (1, 1));
        assert_eq!(sim.pacer.base, Some(2), "judged by nothing");
        assert!(sim.pacer.reserve().lowered_lead().is_some());
    }

    /// F-805 mid-stream, the shallow landings otherwise off: on the DELL's
    /// path at its lowest (2), a probe's skip, and the three frames after
    /// it land a refresh shallow, so the guard's run lowers the floor and
    /// the lowest to 1. The path's frames after them land at 2 again. Read
    /// against the leads clean before the lowering (the reference the
    /// reserve kept), they are the display's: the floor-rise rule's check
    /// lands as deep, the floor rises, and the lowest before comes back
    /// with it (the lowering was provisional), within 200 ms and with E
    /// stepped up at most once. Against an empty lead
    /// window every one of them was the reserve's own: E stepped up on each,
    /// no rise ran, and the floor stayed until [`FLOOR_SPAN`] aged the
    /// lowering out.
    #[test]
    fn a_false_floor_mid_stream_rises_back_against_the_lead_before_it() {
        let t = DELL.period_ns;
        let mut sim = dell_path_at_its_lowest();
        let (counts, steps) = (sim.pacer.counts(), dell_entry(&sim).counts().steps_up);
        let last = sim.starts.last().expect("a frame").target_ns;
        sim.pacer.probe();
        // The skip leaves last + T empty: the next three frames' targets.
        sim.shallow_until = last + 4 * t + t / 2;
        assert!(
            sim.run_until(100, |sim| sim.pacer.base == Some(1)),
            "lowered"
        );
        let lowered = sim.now;
        assert!(
            sim.run_until(1_000, |sim| sim.pacer.base == Some(2)),
            "{:?}",
            sim.pacer.counts()
        );
        let after = sim.pacer.counts();
        assert!(
            sim.now - lowered <= 200 * MS,
            "back after {} ms",
            (sim.now - lowered) / MS
        );
        assert_eq!(sim.pacer.floor(), Some(2));
        assert_eq!(
            after.lowest_restores,
            counts.lowest_restores + 1,
            "{after:?}"
        );
        assert_eq!(
            after.rise_checks_deep,
            counts.rise_checks_deep + 1,
            "{after:?}"
        );
        assert!(
            dell_entry(&sim).counts().steps_up <= steps + 1,
            "E stepped {} times",
            dell_entry(&sim).counts().steps_up - steps
        );
    }

    /// Presented times a nanosecond either way, frame by frame.
    fn nanosecond_jitter(id: u64) -> i64 {
        if id.is_multiple_of(2) { 1 } else { -1 }
    }

    /// F-710 report, minor 7: a stream of frames exactly
    /// [`IDLE_GAP_PERIODS`] refreshes apart is one stream, whatever its
    /// presented times' jitter: the reserve reads each of its frames. One
    /// a refresh slower comes after idle each time, and is not read.
    #[test]
    fn a_stream_eight_refreshes_apart_is_read_whatever_its_jitter() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.jitter_of = Some(nanosecond_jitter);
        sim.run(200);
        assert!(sim.pacer.reserve.learned());
        for (gap, idle) in [(IDLE_GAP_PERIODS, 0), (IDLE_GAP_PERIODS + 1, 20)] {
            // A rest, then a frame after it (not read) and 20 more `gap`
            // refreshes apart.
            sim.deliver(sim.now + 100 * MS);
            let before = sim.pacer.counts().off_after_idle;
            let from = sim.starts.len();
            for _ in 0..21 {
                // Asked a refresh short of the gap: the frame's lead takes
                // it to the next.
                sim.after_idle((gap - 1) * t);
            }
            sim.deliver(sim.now + 100 * MS);
            let gaps = sim.target_gaps(from);
            assert!(gaps.iter().all(|&g| g == gap), "{gaps:?}");
            let off = sim.pacer.counts().off_after_idle - before;
            assert_eq!(off, 1 + idle, "gap {gap}");
        }
    }

    /// The rounding [`Pacer::presented_after_idle`] counts with, at F-775's
    /// lone frame: a frame after idle presented eight refreshes and a
    /// nanosecond after the newest is no lone frame (its reading goes to
    /// the floor as it reads, below the lowest), nor at a nanosecond under
    /// eight and a half; from eight and a half on it is (a rest, at the
    /// lowest).
    #[test]
    fn a_frame_eight_refreshes_on_is_no_lone_frame() {
        let t = DELL.period_ns;
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        let mut frame = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .copied()
            .next()
            .expect("a frame in flight");
        frame.after_idle = true;
        let previous = sim.pacer.window.newest();
        let eight = IDLE_GAP_PERIODS * t;
        for (gap, floor) in [
            (eight + 1, 1),
            (eight + t / 2 - 1, 1),
            (eight + t / 2, 2),
            (eight + t, 2),
        ] {
            let mut pacer = sim.pacer.clone();
            pacer.shallow = Some((1, FLOOR_DROP_READINGS - 1));
            let held = pacer.shallow_reading(&frame, previous + gap, Some(previous), 1, false);
            assert!(!held);
            // The run ends; a lone frame held at the lowest opens its own
            // (F-806).
            let run = (floor == 2).then_some((1, LONE_GUARD_READINGS - 1));
            assert_eq!(pacer.shallow, run, "the run ends");
            assert_eq!(pacer.window.floor(), Some(floor), "{gap} ns on");
        }
    }

    /// F-781's limit: a stream slower than the display but not after idle
    /// (every third refresh of the DELL) is not guarded. Each of its
    /// frames comes after an empty target, and one that lands below the
    /// path's lowest lowers the floor at once, as a steady reading does;
    /// only a run opened after a skip or probe waits for the readings after
    /// it.
    #[test]
    fn a_shallower_landing_in_a_slow_stream_lowers_the_floor() {
        let t = DELL.period_ns;
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        let from = sim.starts.len();
        for _ in 0..10 {
            sim.after_idle(2 * t);
        }
        assert!(
            sim.target_gaps(from).iter().all(|&gap| gap == 3),
            "{:?}",
            sim.target_gaps(from)
        );
        assert_eq!(sim.pacer.floor(), Some(2));
        sim.shallow = Some((1_000, 0));
        sim.after_idle(2 * t);
        sim.after_idle(2 * t);
        sim.deliver(sim.now + 2 * t);
        assert!(sim.last_late(2).contains(&1), "{:?}", sim.last_late(4));
        assert_eq!(sim.pacer.floor(), Some(1));
    }

    /// The rest-then-move scene on 3 drawables, as the 2026-11-20 window's
    /// `P3R-dell-r2` read it: the first burst comes after a rest, starts a
    /// refresh deep, and a hold lands on each startup probe, so they read
    /// no drain and leave a floor a refresh above the steady path. The
    /// confirming probe drains it [`PROBE_FIRST_GAP`] on, and each burst
    /// after a later rest is at the steady depth within drawables + 2
    /// frames, its first frame landing a refresh deeper. Without that
    /// probe nothing probes the floor again, and every burst runs a refresh
    /// deep.
    #[test]
    fn a_queue_the_startup_probes_missed_is_drained_once() {
        let mut sim = dell(600 * US);
        let bound = DELL.drawables() as usize + 2;
        sim.run(1);
        sim.deliver(sim.now + 2_000 * MS);
        sim.holds.push_back((0, 1));
        sim.probe_holds.extend([(1, 1), (2, 1)]);
        sim.run(330);
        let counts = sim.pacer.counts();
        let late: Vec<i64> = sim.readings.iter().map(|reading| reading.late).collect();
        let case = format!("first burst: {late:?} {counts:?}");
        assert!(
            late[late.len() - 200..].iter().all(|&late| late == 1),
            "{case}"
        );
        assert_eq!(counts.startup_probes, 2, "{case}");
        assert_eq!(counts.probes, 3, "{case}");
        let confirmed = sim.probed_at[2];
        let first = sim.glasses.iter().position(|&glass| glass > confirmed);
        let drained = first.expect(&case) + bound;
        assert!(late[..drained].contains(&2), "{case}");
        assert!(late[drained..].iter().all(|&late| late == 1), "{case}");
        sim.idle_extra = vec![1];
        for rest in 0..3 {
            sim.deliver(sim.now + 100 * MS);
            let from = sim.readings.len();
            sim.after_idle(1_900 * MS);
            sim.run(330);
            let late: Vec<i64> = sim.readings[from..]
                .iter()
                .map(|reading| reading.late)
                .collect();
            let case = format!("rest {rest}: {late:?}");
            let first = late.iter().position(|&late| late == 1).expect(&case);
            assert!(first <= bound, "{case}");
            assert!(late[first..].iter().all(|&late| late == 1), "{case}");
        }
        assert_eq!(
            sim.pacer.counts().probes,
            3,
            "one confirming probe, no more"
        );
    }

    /// The confirming probe is taken on a steady frame's reading only: over
    /// frames 250 ms apart, each after idle, it decides nothing (a probe
    /// due on one is dropped), and the next burst takes it on a steady
    /// reading at the floor.
    #[test]
    fn the_confirming_probe_waits_for_a_steady_frame() {
        let mut sim = dell(600 * US);
        sim.run(20);
        let startup = sim.pacer.counts();
        assert_eq!(
            (startup.startup_probes, startup.probes),
            (2, 2),
            "{startup:?}"
        );
        for _ in 0..12 {
            sim.after_idle(250 * MS);
        }
        let idle = sim.pacer.counts();
        assert_eq!((idle.probes, idle.dropped_after_idle), (2, 0), "{idle:?}");
        let from = sim.starts.len();
        sim.run(80);
        let burst = sim.pacer.counts();
        assert_eq!(
            (burst.probes, burst.dropped_after_idle),
            (3, 0),
            "{burst:?}"
        );
        assert!(sim.last_late(10).iter().all(|&late| late == 1));
        // Taken a quarter second into the burst, past its first holds.
        let gaps = sim.target_gaps(from);
        let probe = gaps.iter().position(|&gap| gap == 2).expect("the confirm");
        let into = sim.starts[from + probe + 1].target_ns - sim.starts[from].target_ns;
        assert!(into >= PROBE_FIRST_GAP.as_nanos() as u64, "{into} ns");
    }

    /// Bursts shorter than [`PROBE_FIRST_GAP`] never take the confirming
    /// probe: it decides nothing and drops nothing, burst after burst.
    #[test]
    fn short_bursts_never_take_the_confirming_probe() {
        let mut sim = dell(600 * US);
        sim.run(20);
        let before = sim.pacer.counts();
        for _ in 0..20 {
            sim.after_idle(400 * MS);
            sim.run(2);
        }
        let after = sim.pacer.counts();
        assert_eq!(after.probes, before.probes, "{after:?}");
        assert_eq!(
            after.dropped_after_idle, before.dropped_after_idle,
            "{after:?}"
        );
    }

    /// A confirming probe taken on a burst's last reading is dropped by the
    /// frame after the rest that follows, and taken again a quarter second
    /// into the next burst.
    #[test]
    fn a_dropped_confirming_probe_is_taken_again() {
        let mut sim = dell(600 * US);
        // Frames up to the one whose reading comes after the due time.
        let mut frames = 0;
        while !sim.pacer.confirm_at.is_some_and(|due| {
            sim.starts
                .last()
                .is_some_and(|start| start.target_ns >= due)
        }) {
            assert!(frames < 1_000, "no confirming probe came due");
            frames += 1;
            sim.run(1);
        }
        assert_eq!(sim.pacer.counts().probes, 2);
        // Its reading takes the confirm; the frame after the rest drops it.
        sim.deliver(sim.now + 50 * MS);
        let decided = sim.pacer.counts();
        assert_eq!(decided.probes, 3);
        sim.after_idle(400 * MS);
        let dropped = sim.pacer.counts();
        assert_eq!(dropped.dropped_after_idle, decided.dropped_after_idle + 1);
        let from = sim.starts.len();
        sim.run(80);
        let counts = sim.pacer.counts();
        assert_eq!(counts.probes, 4, "{counts:?}");
        let gaps = sim.target_gaps(from);
        assert_eq!(gaps.iter().filter(|&&gap| gap == 2).count(), 1, "{gaps:?}");
        sim.run(400);
        assert_eq!(sim.pacer.counts().probes, 4, "once applied, it is done");
    }

    /// The window as it was before its queue (F-340): every floor a scan
    /// of the ring.
    struct ScanWindow {
        at: [u64; FLOOR_SLOTS],
        late: [i8; FLOOR_SLOTS],
        len: usize,
        next: usize,
    }

    impl ScanWindow {
        fn push(&mut self, at: u64, late: i64) {
            if self.len > 0
                && self.at[(self.next + FLOOR_SLOTS - 1) % FLOOR_SLOTS]
                    .saturating_add(FLOOR_SPAN_NS)
                    < at
                && let Some(floor) = self.floor()
            {
                self.put(at, floor);
            }
            self.put(at, late);
        }

        fn put(&mut self, at: u64, late: i64) {
            self.at[self.next] = at;
            self.late[self.next] = late.clamp(i64::from(i8::MIN), i64::from(i8::MAX)) as i8;
            self.next = (self.next + 1) % FLOOR_SLOTS;
            self.len = (self.len + 1).min(FLOOR_SLOTS);
        }

        fn floor(&self) -> Option<i64> {
            if self.len == 0 {
                return None;
            }
            let newest = self.at[(self.next + FLOOR_SLOTS - 1) % FLOOR_SLOTS];
            let mut lowest = i8::MAX;
            for slot in 0..self.len {
                if self.at[slot].saturating_add(FLOOR_SPAN_NS) >= newest {
                    lowest = lowest.min(self.late[slot]);
                }
            }
            Some(i64::from(lowest))
        }
    }

    /// The queue's floor is the scan's after every reading (F-340): bursts
    /// denser than the ring (its count, not the span, ages readings out),
    /// rests longer than the span (the kept floor), readings back in time
    /// (read from the ring until the ring runs forward again), clears, and
    /// latenesses past an i8.
    #[test]
    fn the_floor_queue_reads_as_the_ring_scan() {
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |bound: u64| {
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (x >> 33) % bound
        };
        let gaps = [
            0,
            1,
            MS,
            3 * MS,
            4 * MS,
            8 * MS,
            FLOOR_SPAN_NS - 1,
            FLOOR_SPAN_NS,
            FLOOR_SPAN_NS + 1,
            3 * FLOOR_SPAN_NS,
        ];
        let (mut back_in_time, mut kept, mut cleared) = (0, 0, 0);
        for run in 0..60 {
            let mut window = FloorWindow::new();
            let mut scan = ScanWindow {
                at: [0; FLOOR_SLOTS],
                late: [0; FLOOR_SLOTS],
                len: 0,
                next: 0,
            };
            let mut at = BASE;
            for reading in 0..1_500 {
                // Mostly dense: runs of short gaps fill the ring inside the span.
                let gap = if next(4) == 0 {
                    gaps[next(gaps.len() as u64) as usize]
                } else {
                    gaps[next(4) as usize]
                };
                at = at.saturating_add(gap);
                if run % 3 == 0 && next(200) == 0 {
                    at = at.saturating_sub(next(2 * FLOOR_SPAN_NS));
                    back_in_time += 1;
                }
                if scan.len > 0
                    && scan.at[(scan.next + FLOOR_SLOTS - 1) % FLOOR_SLOTS]
                        .saturating_add(FLOOR_SPAN_NS)
                        < at
                {
                    kept += 1;
                }
                if next(500) == 0 {
                    window.clear();
                    scan.len = 0;
                    scan.next = 0;
                    // The kept floor goes with the readings (F-449).
                    assert_eq!(window.floor(), None, "cleared, run {run}");
                    cleared += 1;
                }
                let late = match next(40) {
                    0 => 300,
                    1 => -300,
                    _ => next(7) as i64 - 2,
                };
                window.push(at, late);
                scan.push(at, late);
                assert_eq!(
                    window.floor(),
                    scan.floor(),
                    "run {run}, reading {reading}, at {at}, late {late}"
                );
                assert_eq!(window.len, scan.len);
            }
        }
        assert!(
            back_in_time > 10 && kept > 10 && cleared > 10,
            "{back_in_time} {kept} {cleared}"
        );
    }

    /// Ring overwrites drop the queue's front when it sits at the overwritten
    /// slot, even when the queue is full of strictly rising readings, and a
    /// back-in-time scan rebuilds the queue once the ring runs forward again
    /// (F-340).
    #[test]
    fn the_floor_queue_drops_overwritten_front_and_rebuilds_after_scan() {
        // Case A: slot 0 holds the minimum (-5) for a full ring inside
        // FLOOR_SPAN_NS; slot 1 holds 0; the overwrite of slot 0 with 3 must
        // drop slot 0 from the queue front so the floor rises to 0, not 3.
        let mut window = FloorWindow::new();
        let mut scan = ScanWindow {
            at: [0; FLOOR_SLOTS],
            late: [0; FLOOR_SLOTS],
            len: 0,
            next: 0,
        };
        window.push(BASE, -5);
        scan.push(BASE, -5);
        window.push(BASE + MS, 0);
        scan.push(BASE + MS, 0);
        for i in 2..FLOOR_SLOTS {
            let at = BASE + (i as u64) * MS;
            window.push(at, 3);
            scan.push(at, 3);
            assert_eq!(window.floor(), Some(-5));
            assert_eq!(window.floor(), scan.floor());
        }
        let overwrite_at = BASE + (FLOOR_SLOTS as u64) * MS;
        window.push(overwrite_at, 3);
        scan.push(overwrite_at, 3);
        assert_eq!(scan.floor(), Some(0));
        assert_eq!(window.floor(), Some(0));

        // Case B: a full queue of strictly rising latenesses (-128..=127)
        // inside FLOOR_SPAN_NS drops slot 0 cleanly on the next overwrite.
        window.clear();
        scan.len = 0;
        scan.next = 0;
        for i in 0..FLOOR_SLOTS {
            let at = BASE + (i as u64) * MS;
            let late = (i as i64) - 128;
            window.push(at, late);
            scan.push(at, late);
            assert_eq!(window.floor(), scan.floor());
        }
        assert_eq!(window.held, FLOOR_SLOTS);
        window.push(BASE + (FLOOR_SLOTS as u64) * MS, 127);
        scan.push(BASE + (FLOOR_SLOTS as u64) * MS, 127);
        assert_eq!(scan.floor(), Some(-127));
        assert_eq!(window.floor(), Some(-127));

        // Case C: after a back-in-time put, scan_puts counts down to 0 and
        // rebuilds the queue so the O(1) path reads the ring's current floor.
        window.clear();
        scan.len = 0;
        scan.next = 0;
        for &(at, late) in &[
            (BASE + 100 * MS, 2),
            (BASE + 200 * MS, 5),
            (BASE + 150 * MS, 1),
        ] {
            window.push(at, late);
            scan.push(at, late);
            assert_eq!(window.floor(), scan.floor());
        }
        assert_eq!(window.scan_puts, FLOOR_SLOTS);
        for i in 0..FLOOR_SLOTS {
            let at = BASE + (151 + i as u64) * MS;
            let late = if i == 10 { 0 } else { 4 };
            window.push(at, late);
            scan.push(at, late);
            assert_eq!(window.floor(), scan.floor());
        }
        assert_eq!(window.scan_puts, 0);
        assert_eq!(scan.floor(), Some(0));
        assert_eq!(window.floor(), Some(0));
        // Aging out the `0` entry on the rebuilt queue leaves `4`.
        let aged = BASE + (151 + 10) * MS + FLOOR_SPAN_NS + 1;
        window.push(aged, 4);
        scan.push(aged, 4);
        assert_eq!(scan.floor(), Some(4));
        assert_eq!(window.floor(), Some(4));
    }

    /// A reading more than [`FLOOR_SPAN`] after the newest keeps the floor
    /// before it, as read with it; one exactly [`FLOOR_SPAN`] after keeps
    /// nothing (the newest is still in the span), nor does one after a
    /// clear. The kept floor leaves the span as any reading does.
    #[test]
    fn a_reading_after_a_rest_keeps_the_floor_before_it() {
        let span = FLOOR_SPAN_NS;
        let mut window = FloorWindow::new();
        window.push(BASE, 1);
        window.push(BASE + span, 3);
        assert_eq!((window.floor(), window.len), (Some(1), 2));
        let rest = BASE + 2 * span + 1;
        window.push(rest, 3);
        assert_eq!((window.floor(), window.len), (Some(1), 4));
        window.push(rest + span, 3);
        assert_eq!(window.floor(), Some(1));
        window.push(rest + span + 1, 3);
        assert_eq!(window.floor(), Some(3));
        window.clear();
        window.push(rest + 5 * span, 2);
        assert_eq!((window.floor(), window.len), (Some(2), 1));
    }

    /// A startup queue of any depth drains: each startup probe that
    /// lowers the reading is followed by another, and two in a row that
    /// change nothing end them. A queue d deep costs d + 2 startup probes,
    /// and one more confirms the floor they leave.
    #[test]
    fn a_startup_queue_drains_however_deep() {
        for deep in 0..=3 {
            let mut sim = dell(600 * US);
            sim.holds.push_back((0, deep));
            sim.run(600);
            let counts = sim.pacer.counts();
            assert_eq!(sim.pacer.floor(), Some(1), "{deep} deep: {counts:?}");
            assert!(sim.last_late(300).iter().all(|&late| late == 1));
            assert_eq!(counts.startup_probes, deep + 2, "{deep} deep");
            assert_eq!(counts.probes, counts.startup_probes + 1);
            assert_eq!((counts.skips, counts.floor_rises), (0, 0));
        }
    }

    /// A hold that lands on a startup probe hides its drain: the probe
    /// after it changes nothing. One more probe is taken, so the startup
    /// queue still drains, wherever the hold lands.
    #[test]
    fn a_hold_during_the_startup_probes_still_drains_the_queue() {
        for at in [3, 6, 9, 12, 16, 20, 30] {
            for (deep, held) in [(1, 1), (2, 1), (2, 2), (0, 1)] {
                let mut script = vec![Some(1 + deep)];
                script.extend(std::iter::repeat_n(Some(1), 900));
                script[at] = Some(1 + held);
                let mut sim = Sim::new(DELL, 1, 0, 600 * US);
                sim.script = Some(script);
                sim.run(900);
                let case = format!("{deep} deep, held {held} at frame {at}");
                assert_eq!(sim.pacer.floor(), Some(1), "{case}");
                assert!(sim.last_late(300).iter().all(|&late| late == 1), "{case}");
            }
        }
    }

    /// The floor is the lowest reading over [`FLOOR_SPAN`], not over the
    /// ring: on the LG (the ring holds 3.4 s there) with no floor-rise rule,
    /// a path a refresh deeper becomes the floor when the last reading at
    /// the old floor is a second old.
    #[test]
    fn the_floor_is_the_lowest_reading_over_one_second() {
        let mut sim = Sim::new(LG, 1, 250 * US as i64, MS);
        sim.pacer.rise_readings = u32::MAX;
        sim.run(300);
        sim.deadline += LG.period_ns;
        sim.run(200);
        let last_low = sim.readings.iter().rposition(|reading| reading.late == 1);
        let raised = sim.readings.iter().position(|reading| reading.floor == 2);
        let (Some(last_low), Some(raised)) = (last_low, raised) else {
            panic!("the path went deeper and the floor followed")
        };
        let after = sim.glasses[raised] - sim.glasses[last_low];
        let span = FLOOR_SPAN.as_nanos() as u64;
        assert!(
            (span..=span + 2 * LG.period_ns).contains(&after),
            "{after} ns"
        );
    }

    /// Calls made late (the host's cost, not m's) land late and drain, but
    /// never count toward a floor rise, however many in a row.
    #[test]
    fn cost_misses_drain_but_never_raise_the_floor() {
        let mut sim = dell(600 * US);
        sim.run(300);
        sim.call_late = 2 * MS;
        sim.run(40);
        sim.call_late = 0;
        sim.run(300);
        let counts = sim.pacer.counts();
        assert!(counts.skips >= 3, "{counts:?}");
        assert_eq!(counts.floor_rises, 0, "{counts:?}");
        assert_eq!(sim.pacer.floor(), Some(1));
        assert!(sim.last_late(200).iter().all(|&late| late == 1));
        let entry = sim.pacer.reserve().report().entries[0].expect("the DELL's entry");
        assert!(entry.counts().cost_misses >= 3, "{:?}", entry.counts());
    }

    /// A floor above the path's lowest is probed [`PROBE_FIRST_GAP`] after
    /// it rose and twice that after the first probe. Two probes that change
    /// nothing make it the path's lowest (F-758), and then it is rechecked
    /// [`RECHECK_FIRST_GAP`] after that, and again twice that after the
    /// first: the path still deep, both rechecks read it unchanged, and no
    /// other probe runs in about 200 s of frames (the owner's ruling,
    /// 2026-12-09: each recheck repeats a refresh; ended at the second
    /// unchanged one, not the first).
    #[test]
    fn a_raised_floor_is_probed_twice_then_rechecked_twice() {
        let mut sim = dell(600 * US);
        sim.run(200);
        assert_eq!(sim.pacer.base, Some(1));
        sim.deadline += DELL.period_ns;
        let (startup, readings) = (sim.probed_at.len(), sim.readings.len());
        // About 200 s of frames: past three rechecks at the longest gap the
        // rechecks once had (64 s).
        sim.run(33_000);
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        let counts = sim.pacer.counts();
        assert_eq!((counts.rebases, counts.rechecks), (1, 2), "{counts:?}");
        assert_eq!(sim.pacer.recheck, Some(Recheck::Done));
        let probes = &sim.probed_at[startup..];
        assert_eq!(probes.len(), LADDER_PROBES as usize + 2, "{probes:?}");
        // A gap starts at the first judged reading at the floor, a few
        // frames after the rise or the probe before.
        let risen = sim.readings[readings..]
            .iter()
            .position(|reading| reading.floor == 2)
            .map(|at| sim.glasses[readings + at])
            .expect("the floor rose");
        let expected = [
            PROBE_FIRST_GAP_NS,
            2 * PROBE_FIRST_GAP_NS,
            RECHECK_FIRST_GAP_NS,
            2 * RECHECK_FIRST_GAP_NS,
        ];
        let gaps = std::iter::once(probes[0] - risen)
            .chain(probes.windows(2).map(|pair| pair[1] - pair[0]));
        for (gap, expected) in gaps.zip(expected) {
            assert!(
                (expected..expected + 50 * MS).contains(&gap),
                "{gap} ns, expected {expected}"
            );
        }
    }

    /// The ladder starts again at each floor change, before the reading
    /// that moved the floor is judged (rule 4): the floor below's timed
    /// probe goes with it (one already due runs at the new floor:
    /// [`a_floor_change_in_a_probe_plans_wait_keeps_the_probe`]). Floor 2's
    /// second probe falls due 30 ms after
    /// the path goes a refresh deeper; floor 3's first probe comes
    /// [`PROBE_FIRST_GAP`] after the rise, not at the rise.
    #[test]
    fn the_ladder_starts_again_at_a_floor_change() {
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += DELL.period_ns;
        let startup = sim.probed_at.len();
        assert!(sim.run_until(1_000, |sim| sim.probed_at.len() > startup));
        assert!(sim.run_until(100, |sim| sim.pacer.probe_at.is_some()));
        let due = sim.pacer.probe_at.expect("floor 2's second probe");
        assert!(sim.run_until(1_000, |sim| {
            sim.glasses
                .last()
                .is_some_and(|&glass| glass + 30 * MS >= due)
        }));
        sim.deadline += DELL.period_ns;
        let readings = sim.readings.len();
        assert!(sim.run_until(1_000, |sim| sim.pacer.floor() == Some(3)));
        let risen = sim.readings[readings..]
            .iter()
            .position(|reading| reading.floor == 3)
            .map(|at| sim.glasses[readings + at])
            .expect("the floor rose");
        let before = sim.probed_at.len();
        assert!(sim.run_until(1_000, |sim| sim.probed_at.len() > before));
        let gap = sim.probed_at[before] - risen;
        assert!(
            (PROBE_FIRST_GAP_NS..PROBE_FIRST_GAP_NS + 50 * MS).contains(&gap),
            "{gap} ns after the rise to 3"
        );
    }

    /// A ladder probe that drains the floor to a level still above the
    /// path's lowest changed something: the ladder starts again there, a
    /// floor no probe has tested, rather than taking it as the path's
    /// lowest. Floor 3 over a lowest of 1: the first probe finds the path
    /// three deep; the path is back to one deep before the second probe,
    /// which drains a refresh of the queue that leaves (floor 2); floor 2's
    /// ladder drains the rest.
    #[test]
    fn a_probe_that_drains_to_a_floor_above_the_lowest_starts_the_ladder_again() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += 2 * t;
        assert!(sim.run_until(1_000, |sim| sim.pacer.floor() == Some(3)));
        let probes = sim.probed_at.len();
        assert!(sim.run_until(1_000, |sim| sim.probed_at.len() > probes));
        sim.run(20);
        sim.deadline -= 2 * t;
        sim.run(3_000);
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        assert!(sim.last_late(8).iter().all(|&late| late == 1));
        assert_eq!(sim.pacer.counts().rebases, 0);
    }

    /// F-758: a lowest floor read too low on arrival is raised by the
    /// ladder. The DELL lands its first frames a refresh shallower (20 in
    /// the 2026-12-08 window run; 60 here, so the startup probes end among
    /// them), so its startup probes read 1 on a path two deep; two probes
    /// of the floor 2 that follow change nothing, so 2 is the path's
    /// lowest. After the startup's confirmation, the only probes in the
    /// next minute are its two rechecks (each reads it unchanged), and the
    /// floor stays.
    #[test]
    fn a_lowest_floor_too_low_on_arrival_is_raised_by_the_ladder() {
        let mut sim = dell_path();
        sim.shallow_until = BASE + 60 * DELL.period_ns;
        let mut read_1 = false;
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
            read_1 |= sim.pacer.base == Some(1);
        }
        assert!(read_1, "the arrival's lowest floor");
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        let (counts, readings) = (sim.pacer.counts(), sim.readings.len());
        while sim.now < BASE + 62_000 * MS {
            sim.run(1);
        }
        assert!(
            sim.readings[readings..]
                .iter()
                .all(|reading| reading.floor == 2)
        );
        let now = sim.pacer.counts();
        assert_eq!(now.rebases, 1);
        assert_eq!(now.probes - counts.probes, now.rechecks - counts.rechecks);
        assert_eq!(now.rechecks - counts.rechecks, 2, "{now:?}");
        assert_eq!(sim.pacer.recheck, Some(Recheck::Done));
    }

    /// F-691 (b): a frame planned after a probe that lands a refresh below
    /// the path's lowest floor, alone (the DELL shows the first frame
    /// after an empty refresh a refresh early about a quarter of the
    /// time), does not lower the floor: the next frame lands at the floor
    /// again, and the landing is dropped. The positive control: it did
    /// land shallower.
    #[test]
    fn a_lone_shallower_landing_after_a_probe_keeps_the_floor() {
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        let (from, readings) = (sim.starts.len(), sim.readings.len());
        sim.shallow = Some((1_000, 0));
        sim.pacer.confirm_at = Some(sim.now);
        while sim.now < BASE + 3_000 * MS {
            sim.run(1);
        }
        assert!(
            sim.readings[readings..]
                .iter()
                .all(|reading| reading.floor == 2)
        );
        assert_eq!(
            sim.depths(from).iter().filter(|&&depth| depth == 1).count(),
            1
        );
        let counts = sim.pacer.counts();
        assert_eq!(
            (counts.shallow_held, counts.shallow_dropped),
            (1, 1),
            "{counts:?}"
        );
    }

    /// F-691 (b): a path back a refresh shallower than its lowest floor
    /// lowers the floor on the [`FLOOR_DROP_READINGS`]th reading in a row
    /// there: every frame from the probe's on lands a refresh shallower.
    #[test]
    fn a_path_back_a_refresh_shallower_lowers_the_floor_on_the_third_reading() {
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        let readings = sim.readings.len();
        sim.shallow = Some((1_000, 1_000));
        sim.pacer.confirm_at = Some(sim.now);
        while sim.now < BASE + 3_000 * MS {
            sim.run(1);
        }
        let first = readings
            + sim.readings[readings..]
                .iter()
                .position(|reading| reading.late == 1)
                .expect("a landing a refresh shallower");
        let floors: Vec<i64> = sim.readings[first..first + 3]
            .iter()
            .map(|reading| reading.floor)
            .collect();
        assert_eq!(floors, [2, 2, 1]);
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        let counts = sim.pacer.counts();
        assert_eq!(
            (counts.shallow_held, counts.shallow_dropped),
            (1, 0),
            "{counts:?}"
        );
    }

    /// F-691 (b): a frame after idle lands where the display puts it, not
    /// where the path does. Below the path's lowest it ends a run of
    /// shallower landings, as a reading at the lowest does, and it opens
    /// none. The same reading of a frame not after idle carries the run and
    /// opens one (the positive control).
    #[test]
    fn a_frame_after_idle_below_the_lowest_is_not_a_shallower_landing() {
        for after_idle in [true, false] {
            let mut sim = dell_path();
            while sim.now < BASE + 2_000 * MS {
                sim.run(1);
            }
            assert_eq!(sim.pacer.base, Some(2));
            let mut frame = sim
                .pacer
                .unread
                .iter()
                .flatten()
                .copied()
                .next()
                .expect("a frame in flight");
            frame.after_idle = after_idle;
            let dropped = sim.pacer.counts().shallow_dropped;
            sim.pacer.shallow = Some((1, FLOOR_DROP_READINGS - 1));
            let level = sim.pacer.shallow_guard(&frame, 1, false);
            if after_idle {
                assert_eq!((level, sim.pacer.shallow), (Some(1), None), "ends the run");
                assert_eq!(sim.pacer.counts().shallow_dropped, dropped + 1);
            } else {
                assert_eq!(
                    (level, sim.pacer.shallow),
                    (None, Some((1, FLOOR_DROP_READINGS - 2))),
                    "carried"
                );
            }
            sim.pacer.shallow = None;
            sim.pacer.judge_from = Some(frame.target_ns);
            let level = sim.pacer.shallow_guard(&frame, 1, false);
            assert_eq!(level, after_idle.then_some(1), "opens one: {}", !after_idle);
        }
    }

    /// F-691 (b): a run of shallower landings lowers the floor to the
    /// highest of its readings: 0, 1 and 0 under a lowest of 2 read 1 on the
    /// [`FLOOR_DROP_READINGS`]th, not the last reading or the first.
    #[test]
    fn a_run_of_shallower_landings_lowers_the_floor_to_its_highest() {
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!(sim.pacer.base, Some(2));
        let mut frame = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .copied()
            .next()
            .expect("a frame in flight");
        frame.after_idle = false;
        sim.pacer.shallow = None;
        sim.pacer.judge_from = Some(frame.target_ns);
        let levels = [0, 1, 0].map(|late| sim.pacer.shallow_guard(&frame, late, false));
        assert_eq!(FLOOR_DROP_READINGS, 3);
        assert_eq!(levels, [None, None, Some(1)]);
        assert_eq!(sim.pacer.shallow, None);
    }

    /// A reading the shallow guard holds is not at the floor: judged, it
    /// runs no probe rule. With floor 2's ladder done over a lowest of 1, a
    /// held reading neither makes 2 the path's lowest nor fires a probe;
    /// the same reading not held does (the positive control).
    #[test]
    fn a_held_reading_runs_no_probe_rule() {
        for held in [true, false] {
            let mut sim = dell(600 * US);
            sim.run(200);
            sim.deadline += DELL.period_ns;
            assert!(sim.run_until(1_000, |sim| sim.pacer.floor() == Some(2)));
            assert_eq!(sim.pacer.base, Some(1));
            let frame = sim
                .pacer
                .unread
                .iter()
                .flatten()
                .copied()
                .find(|frame| !frame.lead.is_check())
                .expect("a frame in flight");
            sim.pacer.probe_at = None;
            sim.pacer.probe_gap_ns = LADDER_DONE_GAP_NS;
            sim.pacer.skip_due = 0;
            sim.pacer.judge_from = None;
            let probes = sim.pacer.counts().probes;
            sim.pacer
                .judge(&frame, 1, 2, Landing::Off, frame.target_ns, None, held);
            assert_eq!(
                (sim.pacer.base, sim.pacer.counts().rebases),
                if held { (Some(1), 0) } else { (Some(2), 1) },
                "held {held}"
            );
            assert_eq!(sim.pacer.counts().probes, probes, "held {held}");
        }
    }

    /// A path that comes back a refresh shallower after the ladder took its
    /// deeper floor as the path's lowest is found by the first recheck:
    /// until then its frames, each queued a refresh behind the one before,
    /// stay a refresh deep (a miss's skip drains only its own refresh);
    /// the recheck's drain lands a refresh shallower, three readings in a
    /// row, and the floor follows. The lower lowest is rechecked in its
    /// turn, [`RECHECK_FIRST_GAP`] later: one target drained, and the
    /// level under it could be one more. That recheck reads it unchanged,
    /// and so does the next, twice the wait later: then no more.
    #[test]
    fn a_path_back_after_the_ladder_is_found_by_its_recheck() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += t;
        assert!(sim.run_until(1_000, |sim| sim.pacer.counts().rebases == 1));
        let rebased = sim.now;
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        sim.deadline -= t;
        while sim.now < rebased + RECHECK_FIRST_GAP_NS - 200 * MS {
            sim.run(1);
        }
        assert_eq!(sim.pacer.floor(), Some(2));
        assert!(sim.last_late(200).iter().all(|&late| late == 2));
        while sim.now < rebased + RECHECK_FIRST_GAP_NS + 300 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        assert!(sim.last_late(20).iter().all(|&late| late == 1));
        let counts = sim.pacer.counts();
        assert_eq!(
            (counts.rechecks, counts.shallow_held, counts.shallow_dropped),
            (1, 1, 0),
            "{counts:?}"
        );
        assert_eq!(sim.pacer.recheck, Some(Recheck::ARMED));
        let found = sim.now;
        while sim.now < found + RECHECK_FIRST_GAP_NS + 300 * MS {
            sim.run(1);
        }
        assert_eq!(sim.pacer.counts().rechecks, 2);
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: true,
                fast: false
            })
        );
        while sim.now < found + 3 * RECHECK_FIRST_GAP_NS + 600 * MS {
            sim.run(1);
        }
        assert_eq!(sim.pacer.counts().rechecks, 3);
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        assert_eq!(sim.pacer.recheck, Some(Recheck::Done));
    }

    /// A recheck that falls due while the floor stands above the lowest
    /// runs on the first steady reading back at it: the wait runs on
    /// through the floor's moves. The lowest the ladder set, with the path
    /// back a refresh shallower at once (its frames queued a refresh deep);
    /// just before the recheck is due the path goes two refreshes deeper
    /// until the floor rises, then back (a floor change up and one down, as
    /// the DELL's false rises to 3). The recheck falls due while the floor
    /// stands at 3, runs once it is back at the lowest, and finds the path.
    #[test]
    fn a_recheck_due_while_the_floor_is_up_runs_back_at_the_lowest() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += t;
        assert!(sim.run_until(1_000, |sim| sim.pacer.counts().rebases == 1));
        sim.deadline -= t;
        assert!(sim.run_until(100, |sim| sim.pacer.recheck_at.is_some()));
        let due = sim.pacer.recheck_at.expect("the recheck's wait");
        while sim.now < due - 150 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.base, sim.pacer.counts().rechecks), (Some(2), 0));
        sim.deadline += 2 * t;
        assert!(sim.run_until(2_000, |sim| sim.pacer.floor() == Some(3)));
        sim.deadline -= 2 * t;
        let mut due_up = false;
        while sim.pacer.base != Some(1) && sim.now < due + 2_000 * MS {
            due_up |= sim.pacer.floor() == Some(3)
                && sim.glasses.last().is_some_and(|&glass| glass >= due);
            sim.run(1);
        }
        assert!(due_up, "due while the floor stood at 3");
        assert_eq!(sim.pacer.base, Some(1), "found by the recheck");
        assert_eq!(sim.pacer.counts().rechecks, 1);
    }

    /// A lowest floor the ladder set keeps where its recheck stood across a
    /// path change (F-708): a return to a windowed path re-arms nothing
    /// (the full-screen leg between rechecks its own lowest, F-1078 C4a,
    /// which the counts here leave out). Left before its
    /// recheck ran, it is kept armed, and back on its path it is rechecked
    /// [`RECHECK_FIRST_GAP`] after the first steady reading there, so a
    /// path that comes back shallower is found. Left after one recheck read
    /// the path unchanged, it is kept so: back on its path the next runs
    /// twice that wait after the first steady reading there, and finds the
    /// path. Left after two did, it is kept done: back on its path
    /// nothing rechecks it, and a path that comes back shallower stays a
    /// refresh deep (until idle or a re-arm event; the owner's ruling,
    /// 2026-12-09).
    #[test]
    fn a_kept_lowest_keeps_its_recheck_back_on_its_path() {
        let t = DELL.period_ns;
        let full = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        let once = Recheck::Armed {
            tries: 1,
            once: true,
            fast: false,
        };
        for (frames, kept, run) in [
            (300, Recheck::ARMED, 0),
            (1_000, once, 1),
            (3_000, Recheck::Done, 2),
        ] {
            let mut sim = dell(600 * US);
            sim.run(200);
            sim.deadline += t;
            assert!(sim.run_until(1_000, |sim| sim.pacer.counts().rebases == 1));
            sim.run(frames);
            let rechecks = sim.pacer.counts().rechecks;
            assert_eq!(rechecks, run, "{kept:?}");
            sim.pacer.set_path(full);
            sim.run(2_000);
            assert!(
                sim.pacer
                    .path_bases
                    .contains(&Some((PacePath::WINDOWED, 2, Some(kept)))),
                "{kept:?}: {:?}",
                sim.pacer.path_bases
            );
            sim.pacer.set_path(PacePath::WINDOWED);
            assert_eq!(
                (sim.pacer.base, sim.pacer.recheck),
                (Some(2), Some(kept)),
                "{kept:?}"
            );
            // The full-screen leg's own rechecks (F-1078 C4a) are its
            // path's.
            let rechecks = sim.pacer.counts().rechecks;
            sim.run(200);
            sim.deadline -= t;
            let back = sim.now;
            while sim.pacer.base != Some(1) && sim.now < back + 30_000 * MS {
                sim.run(1);
            }
            if kept != Recheck::Done {
                assert_eq!(sim.pacer.base, Some(1), "{kept:?}: found back on its path");
                sim.run(100);
                assert!(sim.last_late(20).iter().all(|&late| late == 1));
                assert_eq!(sim.pacer.counts().rechecks, rechecks + 1);
            } else {
                assert_eq!(sim.pacer.base, Some(2), "not rechecked back on its path");
                assert!(sim.last_late(20).iter().all(|&late| late == 2));
                assert_eq!(sim.pacer.counts().rechecks, rechecks);
            }
        }
    }

    // F-1078 C4a and C4c: the full-screen re-test, and no recheck at 0.

    const FULL: PacePath = PacePath {
        full_screen: true,
        ..PacePath::WINDOWED
    };

    /// The most a direct frame needs ([`direct_need`]).
    const DIRECT_NEED_MAX: i64 = signed_ms(2) + 750 * US as i64;
    /// A direct frame's G-time: the 2026-12-11 direct runs' G-hat after
    /// their entry, 1.4-1.8 ms.
    const DIRECT_GPU: u64 = 1_400 * US;
    /// The G-time of a heavy load: run-1 off-2's, 1.75 s to 8.5 s.
    const LOADED_GPU: u64 = 7_600 * US;
    /// The seeds T1 and T1g run in the floor; `--ignored` runs 200.
    const DIRECT_SEEDS: u64 = 12;
    /// The frames before the window's move into full screen, 0.525 s,
    /// composited two refreshes deep: the 2026-12-11 direct runs' frames
    /// landed two deep from 0.1 s until the move's GPU spike at 0.52-0.54 s.
    const ENTRY_FRAMES: u64 = 63;
    /// The move into full screen on the GPU, frames 63-91 (0.525-0.76 s):
    /// the runs' G-times were 3-14 ms over 0.52-0.76 s.
    const ENTRY_SPIKE: (usize, usize, u64) = (63, 92, 6 * MS);
    /// The first frames' G-time, frames 0-19: the runs' first G-times were
    /// 1.1-2.6 ms and G-hat 2.4-2.6 ms, so E anchored at -0.19 to 0.35 ms.
    const START_GPU: (usize, u64) = (20, 2_500 * US);

    std::thread_local! {
        /// The seed of [`direct_need`]'s draws.
        static DIRECT_SEED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }

    /// The panel's direct full-screen path as the 2026-12-11 runs read it
    /// (F-1078): a frame lands on its target when its GPU ends its need
    /// before it, else a refresh later (or behind the frame before it). The
    /// need is the frame's own: half the frames need 0.4 to 0.75 ms, the
    /// other half 0.75 ms plus two draws of 0 to 1 ms, so a frame needs over
    /// 1 ms about half the time, over 2 ms 14 %, over 2.25 ms 6 %, over
    /// 2.5 ms 1.6 %, and [`DIRECT_NEED_MAX`] at most. The runs' frames at
    /// floor 0 landed late 40-90 % of the time at E 0.75-1.0 ms, 14-33 %
    /// at 2.0, 6-10 % at 2.25 and about 3 % at 2.5 (a refresh's queue
    /// behind a late frame included), and the stuck runs' E of 0.35 ms and
    /// under found no frame that could land at 0. Before the move into full
    /// screen ([`ENTRY_FRAMES`]) the frames are composited, two refreshes
    /// deeper.
    fn direct_need(id: u64) -> i64 {
        let composited = if id < ENTRY_FRAMES {
            2 * PANEL.period_ns as i64
        } else {
            0
        };
        composited + direct_need_drawn(id)
    }

    /// [`direct_need`]'s draw, with no entry.
    fn direct_need_drawn(id: u64) -> i64 {
        let seed = DIRECT_SEED.with(std::cell::Cell::get);
        let coin = shallow_coin(seed, id, false);
        let need = if coin < 500 {
            400 * US + coin * 350 * US / 500
        } else {
            let draws = shallow_coin(seed, id, true) + shallow_coin(!seed, id, true);
            750 * US + draws * US
        };
        need as i64
    }

    /// A full-screen window on the panel's direct path ([`direct_need`]),
    /// entered as the 2026-12-11 runs entered it: composited two refreshes
    /// deep until 0.525 s ([`ENTRY_FRAMES`]), so the startup reads 2; the
    /// move into full screen a GPU spike ([`ENTRY_SPIKE`]); then the floor
    /// comes down to 1, where the frames land clean and nothing probes 0
    /// (the lowest of 1 on a path that can do 0); the first frames heavier
    /// ([`START_GPU`]), so E anchors at about -0.1 ms and descends at the
    /// floor with a refresh of slack. Then [`DIRECT_GPU`]. The floor comes
    /// down a refresh the way the runs' did, by one skipped target draining
    /// a refresh of the queue, but later: the runs' by an acquire move
    /// during the spike, at 0.70 s; the model's, which has no acquire
    /// moves, by the ladder's probe once the spike has ended, its skip at
    /// 0.98 s and the floor at 1.01 s ([`direct_model_lowering_trace`]).
    fn direct(seed: u64, path: PacePath) -> Sim {
        DIRECT_SEED.with(|cell| cell.set(seed));
        let mut sim = Sim::gpu_end(PANEL, 0, 0, MS, DIRECT_GPU);
        sim.need_of = Some(direct_need);
        sim.gpu = vec![
            (0, START_GPU.1),
            (START_GPU.0, DIRECT_GPU),
            (ENTRY_SPIKE.0, ENTRY_SPIKE.2),
            (ENTRY_SPIKE.1, DIRECT_GPU),
        ];
        sim.pacer.set_path(path);
        sim
    }

    /// Frame by frame to `until` from the first target: each frame's E
    /// after it started.
    fn run_to(sim: &mut Sim, until: u64, e: &mut Vec<Option<i64>>) {
        let first = sim.starts.first().map_or(sim.now, |start| start.target_ns);
        while sim
            .starts
            .last()
            .is_none_or(|start| start.target_ns < first + until)
        {
            sim.run(1);
            e.push(sim.pacer.reserve().reserve_ns());
        }
    }

    /// The first frame started with the floor at 0, and its target from the
    /// first frame's, in ns. `None` before the first frame.
    fn first_low(sim: &Sim) -> Option<(usize, u64)> {
        let first = sim.starts.first()?.target_ns;
        sim.floors
            .iter()
            .position(|&floor| floor == Some(0))
            .map(|id| (id, sim.starts[id].target_ns - first))
    }

    /// The first frame whose target is `at` or more after the first frame's.
    fn frame_at(sim: &Sim, at: u64) -> usize {
        let first = sim.starts[0].target_ns;
        sim.starts
            .partition_point(|start| start.target_ns < first + at)
    }

    /// Whether every fall of E frame to frame, once the key's first warm
    /// plan anchored it (by frame 32), is one
    /// [`RESERVE_STEP_DOWN`](crate::RESERVE_STEP_DOWN), or less where one of
    /// the reserve's bounds on a step down cut it short (on an end-lead key
    /// a third, minus a refresh, never binds above the floor): its floor
    /// ([`PACED_RESERVE_MIN`](crate::PACED_RESERVE_MIN) less the median of
    /// the newest G-times: -0.9 ms on [`DIRECT_GPU`], other values while the
    /// start's or the entry's G-times are in it; T1 drawn's seed 63, -874.6
    /// to -900 us), or a step above a miss it remembers (`clean` in
    /// `reserve.rs`), at least
    /// [`FAST_CLEAN_FRAMES_PER_STEP_DOWN`](crate::FAST_CLEAN_FRAMES_PER_STEP_DOWN)
    /// frames after the fall before: PACE-3's own step at its own pace,
    /// nothing C4 adds lowers E (the owner's 2026-11-20 ruling).
    fn e_falls_by_steps(e: &[Option<i64>]) -> Result<(), String> {
        let step = crate::RESERVE_STEP_DOWN.as_nanos() as i64;
        let pace = crate::FAST_CLEAN_FRAMES_PER_STEP_DOWN as usize;
        let mut fell: Option<usize> = None;
        for (id, pair) in e.windows(2).enumerate().skip(32) {
            if let [Some(before), Some(after)] = *pair
                && after < before
            {
                // (was: `before - after != step`; T1 drawn's 200 seeds put
                // E within a step of the floor: seed 63, -874.6 to -900 us.)
                if before - after > step {
                    return Err(format!("frame {}: E {before} to {after}", id + 1));
                }
                if let Some(last) = fell
                    && id - last < pace
                {
                    return Err(format!(
                        "frame {}: E fell {} frames after the fall before",
                        id + 1,
                        id - last
                    ));
                }
                fell = Some(id);
            }
        }
        Ok(())
    }

    /// One direct run to 15 s: (t_low, the repeats in [t_low − 0.1 s,
    /// t_low + 3 s), the share of frames at depth 0 from t_low + 3 s on, E
    /// at the end).
    fn direct_run(seed: u64) -> (u64, u64, f64, i64, Sim) {
        direct_run_on(direct(seed, FULL), seed)
    }

    /// [`direct_run`] on `sim`, made for `seed`.
    fn direct_run_on(mut sim: Sim, seed: u64) -> (u64, u64, f64, i64, Sim) {
        let mut e = Vec::new();
        run_to(&mut sim, 15_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        let case = format!("seed {seed}: {counts:?}");
        let (low, t_low) = first_low(&sim).unwrap_or_else(|| panic!("never at 0: {case}"));
        let from = frame_at(&sim, (t_low + 3_000 * MS).min(14_000 * MS));
        let depths = sim.depths(from);
        let at_zero =
            depths.iter().filter(|&&depth| depth == 0).count() as f64 / depths.len() as f64;
        let burst_from = frame_at(&sim, t_low.saturating_sub(100 * MS)).min(low);
        let burst_to = frame_at(&sim, t_low + 3_000 * MS);
        let repeats = sim.frame_glass[burst_from..burst_to]
            .windows(2)
            .map(|pair| {
                let gap = pair[1].expect("a glass") - pair[0].expect("a glass");
                (gap + sim.period / 2) / sim.period - 1
            })
            .sum();
        if let Err(fall) = e_falls_by_steps(&e) {
            panic!("E fell by more than a step: {fall}: {case}");
        }
        let last_e = sim.pacer.reserve().reserve_ns().expect("E");
        (t_low, repeats, at_zero, last_e, sim)
    }

    /// F-1078 C4a (T1). A full-screen path its entry left a refresh deeper
    /// than it can go ([`direct`]: composited at the startup, then a
    /// refresh lower after the move into full screen) is rechecked a
    /// second after that lowering: its led frames land on
    /// their targets, the guard lowers the floor to 0, and E climbs
    /// to the path's need by today's rule. Before, the lowest held no
    /// recheck, and the frames stayed a refresh deep for the run (17 s in
    /// the 2026-12-11 runs, until a disturbance moved the floor). At 0 the
    /// lowest holds no recheck (C4c). Printed with `--nocapture`: each
    /// seed's t_low, the repeats around it, and E at 15 s.
    #[test]
    fn a_full_screen_lowest_a_refresh_deep_is_rechecked_within_a_second() {
        direct_seeds(0..DIRECT_SEEDS, false);
    }

    /// T1 with E's anchor at the move into full screen drawn per seed from
    /// -1.2 to +1.5 ms ([`drawn_anchor`], [`direct_entered`]; F-1078 F-A):
    /// T1's bars hold with the lowering's keep-alives on, wherever E stands
    /// at the move. It does not pin the keep-alive (was: "an anchor at -0.6
    /// ms or below is the window's relapse ..., which the lowering's
    /// keep-alives hold through E's climb"): the drawn need lands some
    /// frames at 0 early in E's climb, which renews the window with no
    /// keep-alive, and the build with none passes it (round 2, both council
    /// reviews). [`a_full_screen_lowering_to_0_holds_through_es_climb`]
    /// pins it. An anchor high enough lands the frames at 0 before C4's
    /// recheck: not trapped, and printed so.
    #[test]
    fn a_full_screen_lowest_a_refresh_deep_is_rechecked_within_a_second_anchor_drawn() {
        direct_seeds(0..DIRECT_SEEDS, true);
    }

    /// T1 over 200 seeds (r3's read).
    #[test]
    #[ignore = "200 seeded 15 s runs; T1 runs 12 in the floor"]
    fn a_full_screen_lowest_a_refresh_deep_is_rechecked_within_a_second_200_seeds() {
        direct_seeds(0..200, false);
    }

    /// T1 drawn over 200 seeds.
    #[test]
    #[ignore = "200 seeded 15 s runs; T1 drawn runs 12 in the floor"]
    fn a_full_screen_lowest_a_refresh_deep_is_rechecked_within_a_second_anchor_drawn_200_seeds() {
        direct_seeds(0..200, true);
    }

    /// T1's seeds, E's anchor the model's (about -0.1 ms) or `drawn`.
    fn direct_seeds(seeds: std::ops::Range<u64>, drawn: bool) {
        let step = PACED_MARGIN_STEP_UP.as_nanos() as i64;
        let (mut runs, mut trapped) = (0, 0);
        for seed in seeds {
            let (t_low, repeats, at_zero, e, sim) = if drawn {
                // E at the drawn anchor at the move (was: E's first warm
                // plan at it, about 0.7 ms lower than E at the move for
                // anchors at 0 or below: no seed reached -0.6 ms there).
                direct_run_on(
                    direct_entered(seed, FULL, direct_need, drawn_anchor(seed)),
                    seed,
                )
            } else {
                direct_run(seed)
            };
            let counts = sim.pacer.counts();
            let trap = trapped_by_the_startup(&sim);
            println!(
                "seed {seed}: anchor {}, trapped {}, t_low {:.2} s, repeats {repeats}, \
                 depth 0 {:.3}, E {:.2} ms, full-screen rechecks {}, keep-alives {}",
                if drawn {
                    format!("{:.2} ms", drawn_anchor(seed) as f64 / 1e6)
                } else {
                    "the model's".to_owned()
                },
                trap,
                t_low as f64 / 1e9,
                at_zero,
                e as f64 / 1e6,
                counts.full_screen_rechecks,
                counts.keep_alives
            );
            runs += 1;
            trapped += u64::from(trap);
            let case = format!("seed {seed}: t_low {t_low}, E {e}, {counts:?}");
            assert!(t_low <= 3_000 * MS, "floor 0 by 3 s: {case}");
            if trap {
                assert!(counts.full_screen_rechecks >= 1, "{case}");
            }
            // The window's stop rule: a lowering that comes back.
            assert_eq!(counts.lowest_restores, 0, "no lowering refuted: {case}");
            assert!(
                at_zero >= 0.95,
                "depth 0 from t_low + 3 s: {at_zero}: {case}"
            );
            assert!(
                e <= DIRECT_NEED_MAX + step,
                "E a step past the need at most: {case}"
            );
            assert_eq!(
                (sim.pacer.base, sim.pacer.recheck),
                (Some(0), None),
                "a lowest of 0 holds no recheck: {case}"
            );
        }
        if drawn {
            println!("drawn anchors: the startup trapped {trapped} of {runs} seeds");
        } else {
            assert_trapped(trapped, runs);
        }
    }

    /// Whether the entry left the direct path a refresh deep: floor 1 at
    /// 1.5 s, after the move into full screen (the trap C4a takes apart;
    /// the model's floor reaches 1 at 1.01 s, the runs' at 0.75 s).
    fn trapped_by_the_startup(sim: &Sim) -> bool {
        sim.floors[frame_at(sim, 1_500 * MS)] == Some(1)
    }

    /// The direct model traps most seeds, as the 2026-12-11 runs with the
    /// pre-warm off were (3 of 3 direct runs; the model's share is in
    /// [`direct_model_fidelity`]'s table): a test of the trap's way out
    /// that ran on few trapped seeds would test little.
    fn assert_trapped(trapped: u64, runs: u64) {
        assert!(
            trapped * 4 >= runs * 3,
            "the startup trapped {trapped} of {runs} seeds"
        );
    }

    /// F-1078 C4a (T1g). A load that takes the GPU past the reserve's
    /// ceiling from 1.3 s to 8.7 s (run-1 off-2's, G-hat tracking it): a
    /// recheck due meanwhile waits, as its led frames would land where
    /// their GPU ends, and two such verdicts would end the rechecks blind.
    /// It runs once G-hat is back, and finds the path within 3 s of the
    /// load's end.
    #[test]
    fn a_full_screen_recheck_waits_out_a_gpu_load() {
        let mut trapped = 0;
        for seed in 0..DIRECT_SEEDS {
            let mut sim = direct(seed, FULL);
            sim.gpu.extend([(156, LOADED_GPU), (1_044, DIRECT_GPU)]);
            let mut e = Vec::new();
            run_to(&mut sim, 1_500 * MS, &mut e);
            if !trapped_by_the_startup(&sim) {
                continue;
            }
            trapped += 1;
            let before = sim.pacer.counts();
            run_to(&mut sim, 8_700 * MS, &mut e);
            let during = sim.pacer.counts();
            run_to(&mut sim, 15_000 * MS, &mut e);
            let counts = sim.pacer.counts();
            let case = format!("seed {seed}: {counts:?}");
            assert_eq!(during.rechecks, before.rechecks, "none in the load: {case}");
            assert!(
                during.recheck_gpu_waits > before.recheck_gpu_waits,
                "{case}"
            );
            let (_, t_low) = first_low(&sim).unwrap_or_else(|| panic!("never at 0: {case}"));
            assert!(
                (8_700 * MS..11_700 * MS).contains(&t_low),
                "floor 0 within 3 s of the load's end: {t_low}: {case}"
            );
            if let Err(fall) = e_falls_by_steps(&e) {
                panic!("E fell by more than a step: {fall}: {case}");
            }
        }
        assert_trapped(trapped, DIRECT_SEEDS);
    }

    /// F-1078 C4a. A recheck whose frame's GPU ends too late to read the
    /// path (a load that comes on as it runs) is inconclusive where its
    /// landing at the lowest would have read the path unchanged: armed
    /// again, its wait doubled, no unchanged verdict kept.
    #[test]
    fn a_recheck_whose_gpu_ended_late_reads_nothing() {
        let mut sim = direct(1, FULL);
        sim.stop = Some(|pacer| pacer.probe_due == Some(ProbeKind::Recheck));
        sim.run(1_000);
        assert!(sim.stopped, "a recheck came due");
        sim.stopped = false;
        sim.stop = None;
        let from = sim.frames as usize;
        sim.gpu.push((from, LOADED_GPU));
        let counts = sim.pacer.counts();
        assert!(sim.run_until(20, |sim| {
            sim.pacer.counts().recheck_gpu_blind > counts.recheck_gpu_blind
        }));
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: false,
                fast: true
            })
        );
        assert_eq!(sim.pacer.base, Some(1));
    }

    /// A G-time over a refresh: the GPU ends after the next frame's submit.
    const OVER_REFRESH_GPU: u64 = 9_500 * US;

    /// F-1078 C4a (Opus's council MAJOR 2). A recheck whose frame's G-time
    /// is not known yet when it is read (a load over a refresh that comes
    /// on as it runs: its GPU ends after the next frame's submit) is
    /// inconclusive, though the G-hat it was planned with, the light one
    /// before the load, would put its GPU end in time: armed again, its
    /// wait doubled, no unchanged verdict kept.
    #[test]
    fn a_recheck_whose_gpu_time_is_not_known_reads_nothing() {
        let mut sim = direct(1, FULL);
        sim.stop = Some(|pacer| pacer.probe_due == Some(ProbeKind::Recheck));
        sim.run(1_000);
        assert!(sim.stopped, "a recheck came due");
        sim.stopped = false;
        sim.stop = None;
        let from = sim.frames as usize;
        sim.gpu.push((from, OVER_REFRESH_GPU));
        let counts = sim.pacer.counts();
        assert!(
            sim.run_until(20, |sim| {
                sim.pacer.counts().recheck_gpu_blind > counts.recheck_gpu_blind
            }),
            "{:?}",
            sim.pacer.recheck
        );
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: false,
                fast: true
            })
        );
        assert_eq!(sim.pacer.base, Some(1));
    }

    /// F-1078 C4a (the councils' Fable M1(c), Opus MINOR 3). A lowest a
    /// reading lowers is rechecked from the first wait, its doublings
    /// counted afresh and its unchanged verdict dropped, in full screen at
    /// [`FULL_SCREEN_RECHECK_FIRST_GAP`] whatever its recheck stood at; and
    /// each inconclusive verdict doubles the wait to [`RECHECK_MAX_GAP`],
    /// where it stays: 1 s to 64 s in full screen, 4 s to 64 s elsewhere.
    #[test]
    fn a_lowered_lowest_waits_from_the_first_gap_doubling_to_the_most() {
        for (path, waits) in [
            (FULL, [1, 2, 4, 8, 16, 32, 64, 64]),
            (PacePath::WINDOWED, [4, 8, 16, 32, 64, 64, 64, 64]),
        ] {
            let fast = path.full_screen;
            let mut sim = dell_path_at_its_lowest();
            sim.pacer.path = path;
            sim.pacer.base = Some(2);
            sim.pacer.recheck = Some(Recheck::Armed {
                tries: 4,
                once: true,
                fast,
            });
            sim.pacer.read_lower(2, 1);
            assert_eq!(
                sim.pacer.recheck,
                Some(Recheck::Armed {
                    tries: 0,
                    once: false,
                    fast
                }),
                "{path:?}"
            );
            let mut read = [0; 8];
            for wait in &mut read {
                let Some(Recheck::Armed { tries, fast, .. }) = sim.pacer.recheck else {
                    panic!("{path:?}: {:?}", sim.pacer.recheck);
                };
                *wait = Recheck::gap_ns(tries, fast) / 1_000_000_000;
                sim.pacer.recheck_read(false);
            }
            assert_eq!(read, waits, "{path:?}");
        }
    }

    /// F-1078 C4a (the councils' Fable M1(d), Opus MINOR 4). A direct path
    /// from the first frame (no composited entry: model 1 of
    /// [`direct_model_fidelity`]) whose startup settles a refresh deep is
    /// rechecked from that settle, and reaches 0 by 3 s. Without the
    /// startup's arming such a seed held 1 to 15 s. Some seeds are trapped
    /// so, or this tests nothing.
    #[test]
    fn a_full_screen_startup_lowest_is_rechecked_from_its_settle() {
        let mut trapped = 0;
        for seed in 0..32 {
            let mut sim = direct(seed, FULL);
            sim.need_of = Some(direct_need_drawn);
            let mut e = Vec::new();
            run_to(&mut sim, 3_000 * MS, &mut e);
            let settled_at_1 = sim.floors.contains(&Some(1));
            if !settled_at_1 {
                continue;
            }
            trapped += 1;
            let counts = sim.pacer.counts();
            let case = format!("seed {seed}: {counts:?}");
            assert!(first_low(&sim).is_some(), "never at 0: {case}");
            assert_eq!(sim.floors.last(), Some(&Some(0)), "at 0 by 3 s: {case}");
            assert!(counts.full_screen_rechecks >= 1, "{case}");
        }
        assert!(trapped >= 1, "no seed settled at 1");
    }

    /// F-1078 C4a (r3's T5 row, the councils' Fable M1(e), Opus MINOR 5).
    /// A full-screen startup lowest above 0 holds its recheck from its
    /// settle, so a path change right after the confirming probe's skip,
    /// its frames still draining, keeps it: back in full screen the path
    /// takes it back and rechecks it within a second, with no startup
    /// probes again. Before, it was not settled there, and the return
    /// probed from the start.
    #[test]
    fn a_full_screen_startup_lowest_left_mid_drain_is_kept() {
        let mut sim = Sim::gpu_end(PANEL, 2, 0, MS, DIRECT_GPU);
        sim.pacer.set_path(FULL);
        sim.stop = Some(|pacer| {
            pacer.base.is_some_and(|base| base > 0)
                && pacer.confirm_at.is_none()
                && pacer.judge_from.is_some()
        });
        sim.run(1_000);
        assert!(sim.stopped, "the confirming probe's skip spent");
        sim.stopped = false;
        sim.stop = None;
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(2), Some(Recheck::FULL_SCREEN))
        );
        sim.pacer.set_path(PacePath::WINDOWED);
        sim.run(300);
        let counts = sim.pacer.counts();
        sim.pacer.set_path(FULL);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(2), Some(Recheck::FULL_SCREEN)),
            "kept: {counts:?}"
        );
        sim.run(300);
        let now = sim.pacer.counts();
        assert_eq!(now.startup_probes, counts.startup_probes, "{now:?}");
        assert!(
            now.full_screen_rechecks > counts.full_screen_rechecks,
            "{now:?}"
        );
    }

    /// F-1078 C4a (T2). A full-screen path composited two refreshes deep
    /// keeps its floor: its two rechecks, a second and two more after the
    /// startup's confirmation, read it unchanged and end, and against the
    /// same path on the desktop (no full-screen recheck) they cost a skipped
    /// target and a repeat each.
    #[test]
    fn a_composited_full_screen_path_costs_two_rechecks() {
        let mut read = Vec::new();
        for path in [PacePath::WINDOWED, FULL] {
            let mut sim = Sim::gpu_end(PANEL, 2, 0, MS, DIRECT_GPU);
            sim.pacer.set_path(path);
            let mut e = Vec::new();
            run_to(&mut sim, 15_000 * MS, &mut e);
            let counts = sim.pacer.counts();
            let from = frame_at(&sim, 1_000 * MS);
            let case = format!("{path:?}: {counts:?}");
            assert!(
                sim.floors[from..].iter().all(|&floor| floor == Some(2)),
                "{case}"
            );
            read.push((
                counts.full_screen_rechecks,
                counts.probes,
                counts.skipped_targets,
                sim.glass_repeats(0),
                sim.pacer.recheck,
            ));
        }
        let (windowed, full) = (read[0], read[1]);
        assert_eq!(
            (windowed.0, windowed.4, full.0, full.4),
            (0, None, 2, Some(Recheck::Done)),
            "{read:?}"
        );
        assert_eq!(
            (full.1 - windowed.1, full.2, full.3 - windowed.3),
            (2, windowed.2, 2),
            "two probes, two repeats more: {read:?}"
        );
    }

    /// F-1078 (T3). On the desktop nothing changes: a startup lowest holds
    /// no recheck, and a direct-capable path stays where the startup left
    /// it.
    #[test]
    fn a_windowed_startup_lowest_holds_no_recheck() {
        let mut sim = direct(1, PacePath::WINDOWED);
        let mut e = Vec::new();
        run_to(&mut sim, 15_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        assert_eq!(
            (
                counts.rechecks,
                counts.full_screen_rechecks,
                sim.pacer.recheck
            ),
            (0, 0, None),
            "{counts:?}"
        );
        assert_eq!(sim.pacer.base, Some(1), "{counts:?}");
    }

    /// The direct model ([`direct`]) against the 2026-12-11 runs, for the
    /// council (F-1078, the manager's condition on the Sim): per seed, the
    /// floor at 0.5, 1, 1.5, 2 and 3 s and when it first reaches 0; how many
    /// seeds have no floor of 0 by 3 s; each seed's first floor changes;
    /// and, pooled, the share of frames at floor 0 that land late, by E in
    /// 0.25 ms bins (a late frame's queue included, as in the runs). Read
    /// with `--ignored --nocapture`, on this build and on one with C4's
    /// armings off.
    ///
    /// Model 1 is [`direct`]'s GPU with no composited entry (direct from
    /// the first frame): the control that shows which part of the entry
    /// leaves the lowest at 1.
    #[test]
    #[ignore = "prints the direct model's fidelity table"]
    fn direct_model_fidelity() {
        for model in 0..2 {
            println!(
                "== model {model}: {}",
                [
                    "direct() (composited to 0.525 s, GPU spike, heavy start)",
                    "direct()'s GPU, direct from the first frame",
                ][model]
            );
            direct_model_table(model);
        }
    }

    fn direct_model_table(model: usize) {
        const SEEDS: u64 = 32;
        let mut bins = std::collections::BTreeMap::<i64, (u64, u64)>::new();
        let mut stuck = 0;
        for seed in 0..SEEDS {
            let mut sim = direct(seed, FULL);
            let mut e = Vec::new();
            if model == 1 {
                sim.need_of = Some(direct_need_drawn);
            }
            run_to(&mut sim, 15_000 * MS, &mut e);
            let floor_at = |at: u64| sim.floors[frame_at(&sim, at).min(sim.floors.len() - 1)];
            let low = first_low(&sim).map(|(_, t)| t as f64 / 1e9);
            stuck += u64::from(low.is_none_or(|t| t > 3.0));
            let first = sim.starts[0].target_ns;
            let changes: Vec<_> = sim
                .floors
                .iter()
                .enumerate()
                .filter(|&(id, floor)| id == 0 || sim.floors[id - 1] != *floor)
                .take(6)
                .map(|(id, floor)| {
                    let at = (sim.starts[id].target_ns - first) as f64 / 1e9;
                    format!("{at:.3}s:{floor:?}")
                })
                .collect();
            println!("seed {seed}: floor changes {}", changes.join(" "));
            println!(
                "seed {seed}: floor 0.5s:{:?} 1s:{:?} 1.5s:{:?} 2s:{:?} 3s:{:?} | first 0 at {:?} s",
                floor_at(500 * MS),
                floor_at(1_000 * MS),
                floor_at(1_500 * MS),
                floor_at(2_000 * MS),
                floor_at(3_000 * MS),
                low
            );
            for (id, depth) in sim.depths(0).into_iter().enumerate() {
                if sim.floors.get(id) != Some(&Some(0)) {
                    continue;
                }
                let Some(&Some(margin)) = e.get(id) else {
                    continue;
                };
                let bin = bins.entry(margin.div_euclid(250 * US as i64)).or_default();
                bin.0 += 1;
                bin.1 += u64::from(depth > 0);
            }
        }
        println!("no floor 0 by 3 s: {stuck} of {SEEDS} seeds");
        // The composited model (T2's): on the desktop and in full screen.
        for path in [PacePath::WINDOWED, FULL]
            .into_iter()
            .filter(|_| model == 0)
        {
            let mut sim = Sim::gpu_end(PANEL, 2, 0, MS, DIRECT_GPU);
            sim.pacer.set_path(path);
            let mut e = Vec::new();
            run_to(&mut sim, 15_000 * MS, &mut e);
            let floor_at = |at: u64| sim.floors[frame_at(&sim, at).min(sim.floors.len() - 1)];
            println!(
                "composited, full screen {}: floor 0.5s:{:?} 1s:{:?} 3s:{:?} 15s:{:?} | first 0 at {:?}",
                path.full_screen,
                floor_at(500 * MS),
                floor_at(1_000 * MS),
                floor_at(3_000 * MS),
                sim.floors.last().copied().flatten(),
                first_low(&sim).map(|(_, t)| t as f64 / 1e9)
            );
        }
        for (bin, (n, late)) in bins {
            if n >= 20 {
                println!(
                    "E [{:.2}, {:.2}) ms at floor 0: late {:.3} (n {n})",
                    bin as f64 / 4.0,
                    (bin + 1) as f64 / 4.0,
                    late as f64 / n as f64
                );
            }
        }
    }

    /// The direct model's first lowering to 1, frame by frame, for the
    /// council (Fable's M2: what lowers the model's floor, against the
    /// runs' acquire move at 0.70 s): model 0's seeds 0 and 1, and model
    /// 1's seeds 5 and 22. Per frame: the target's time, the floor, the
    /// depth, the G-time, E, and the counts that moved in its step. Read
    /// with `--ignored --nocapture`.
    #[test]
    #[ignore = "prints the direct model's lowering, frame by frame"]
    fn direct_model_lowering_trace() {
        for (model, seed) in [(0, 0), (0, 1), (1, 5), (1, 22)] {
            let mut sim = direct(seed, FULL);
            if model == 1 {
                sim.need_of = Some(direct_need_drawn);
            }
            let first = sim.now;
            let mut steps = Vec::new();
            while sim
                .starts
                .last()
                .is_none_or(|start| start.target_ns < first + 3_000 * MS)
            {
                sim.run(1);
                steps.push((sim.pacer.counts(), sim.pacer.reserve().reserve_ns()));
            }
            let Some(at) = (1..sim.floors.len())
                .find(|&id| sim.floors[id] == Some(1) && sim.floors[id - 1] != Some(1))
            else {
                println!("model {model} seed {seed}: no lowering to 1 by 3 s");
                continue;
            };
            println!("== model {model} seed {seed}: floor 1 from frame {at}");
            let depths = sim.depths(0);
            let origin = sim.starts[0].target_ns;
            for id in at.saturating_sub(14)..(at + 4).min(steps.len()) {
                let gpu = sim
                    .gpu
                    .iter()
                    .filter(|&&(from, _)| from <= id)
                    .map(|&(_, gpu)| gpu)
                    .next_back();
                let (now, e) = steps[id];
                let moved = id.checked_sub(1).map(|before| {
                    let was = steps[before].0;
                    format!(
                        "skips {} skipped {} probes {} startup {} acquire {} held {} \
                         dropped {} confirms {} restores {} rechecks {}",
                        now.skips - was.skips,
                        now.skipped_targets - was.skipped_targets,
                        now.probes - was.probes,
                        now.startup_probes - was.startup_probes,
                        now.acquire_moves - was.acquire_moves,
                        now.shallow_held - was.shallow_held,
                        now.shallow_dropped - was.shallow_dropped,
                        now.lowest_confirms - was.lowest_confirms,
                        now.lowest_restores - was.lowest_restores,
                        now.rechecks - was.rechecks
                    )
                });
                println!(
                    "frame {id} t {:.4} s floor {:?} depth {:?} G {:?} E {:?} | {}",
                    sim.starts
                        .get(id)
                        .map_or(0.0, |start| (start.target_ns - origin) as f64 / 1e9),
                    sim.floors.get(id).copied().flatten(),
                    depths.get(id),
                    gpu,
                    e,
                    moved.unwrap_or_default()
                );
            }
        }
    }

    /// F-1078 C4c (T4). A lowest of 0 holds no recheck, on either path: a
    /// full-screen startup that finds 0 arms none in 120 s, and a windowed
    /// lowest of 1 rechecked down to 0 holds none there.
    #[test]
    fn a_lowest_of_zero_holds_no_recheck() {
        let mut sim = Sim::gpu_end(PANEL, 0, 0, MS, DIRECT_GPU);
        sim.pacer.set_path(FULL);
        let mut e = Vec::new();
        run_to(&mut sim, 120_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck, counts.rechecks),
            (Some(0), None, 0),
            "full screen: {counts:?}"
        );
        let mut sim = direct(1, PacePath::WINDOWED);
        let mut e = Vec::new();
        run_to(&mut sim, 1_500 * MS, &mut e);
        assert_eq!(sim.pacer.base, Some(1));
        sim.pacer.recheck = Some(Recheck::ARMED);
        run_to(&mut sim, 60_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(0), None),
            "windowed: {counts:?}"
        );
        assert!(counts.rechecks >= 1, "windowed: {counts:?}");
    }

    /// F-1078 C4a (T5). Back in full screen, a path takes back its lowest
    /// above 0 with a recheck armed afresh at the full-screen wait,
    /// whatever its recheck was: done (two rechecks read the composited
    /// path unchanged; this entry is direct, its frames queued two deep
    /// behind the desktop's, and two rechecks drain it to 0 within 3 s), or
    /// armed at a doubled wait. A kept 0 takes none.
    #[test]
    fn a_full_screen_return_rechecks_its_lowest() {
        let mut sim = Sim::gpu_end(PANEL, 2, 0, MS, DIRECT_GPU);
        sim.pacer.set_path(FULL);
        let mut e = Vec::new();
        run_to(&mut sim, 6_000 * MS, &mut e);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(2), Some(Recheck::Done))
        );
        sim.pacer.set_path(PacePath::WINDOWED);
        run_to(&mut sim, 9_000 * MS, &mut e);
        DIRECT_SEED.with(|cell| cell.set(1));
        sim.depth = 0;
        sim.need_of = Some(direct_need);
        sim.pacer.set_path(FULL);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(2), Some(Recheck::FULL_SCREEN))
        );
        let rechecks = sim.pacer.counts().full_screen_rechecks;
        run_to(&mut sim, 12_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(0), None),
            "{counts:?}"
        );
        assert!(counts.full_screen_rechecks >= rechecks + 2, "{counts:?}");
        let mut sim = direct(1, PacePath::WINDOWED);
        sim.run(10);
        let doubled = Recheck::Armed {
            tries: RECHECK_DOUBLINGS,
            once: false,
            fast: false,
        };
        sim.pacer.keep_path_base(FULL, 2, Some(doubled));
        sim.pacer.set_path(FULL);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(2), Some(Recheck::FULL_SCREEN))
        );
        sim.pacer.set_path(PacePath::WINDOWED);
        sim.pacer.keep_path_base(FULL, 0, Some(Recheck::ARMED));
        sim.pacer.set_path(FULL);
        assert_eq!((sim.pacer.base, sim.pacer.recheck), (Some(0), None));
    }

    /// F-1078 C4a (T6). The DELL's shallow landings in full screen (a
    /// quarter of the frames after an empty target, half of those right
    /// after a shallow one), against the same path windowed, 32 seeds of
    /// 60 s: the rechecks' false lowerings are refuted as on the desktop,
    /// the floor ends where the path is, and the repeats the full-screen
    /// rechecks add are counted: 105 over the 32 seeds when last measured
    /// (2026-12-17), with 10 lowests restored; the bound is that and a
    /// quarter. Printed with `--nocapture`.
    #[test]
    fn the_dells_shallow_landings_cost_a_few_repeats_in_full_screen() {
        let mut extra = 0_i64;
        let mut restores = 0;
        for seed in 1..=32 {
            let mut repeats = [0; 2];
            for (arm, path) in [PacePath::WINDOWED, FULL].into_iter().enumerate() {
                let mut sim = dell_path();
                sim.seed = seed;
                sim.shallow = Some((250, 500));
                sim.pacer.set_path(path);
                let mut e = Vec::new();
                run_to(&mut sim, 60_000 * MS, &mut e);
                let counts = sim.pacer.counts();
                let case = format!("seed {seed}, {path:?}: {counts:?}");
                assert_eq!(
                    (sim.pacer.floor(), sim.pacer.base),
                    (Some(2), Some(2)),
                    "{case}"
                );
                repeats[arm] = sim.glass_repeats(0) as i64;
                if path.full_screen {
                    restores += counts.lowest_restores;
                }
            }
            extra += repeats[1] - repeats[0];
        }
        println!(
            "full screen against windowed, 32 seeds: {extra} repeats more, {restores} restores"
        );
        assert!(extra <= 132, "{extra} repeats more over 32 seeds");
    }

    /// A frame after idle starts a recheck's wait again: nothing was queued
    /// in front of it, so it read the path as a recheck would (a lone one
    /// below the lowest lowers the floor only as the last of a lone run,
    /// [`LONE_DROP_READINGS`] over [`LONE_DROP_SPAN`], F-781). A burst
    /// after a pause longer than the gap repeats no refresh for a recheck;
    /// the recheck comes [`RECHECK_FIRST_GAP`] into a burst that runs on.
    #[test]
    fn a_burst_after_a_pause_repeats_nothing_for_a_recheck() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += t;
        assert!(sim.run_until(1_000, |sim| sim.pacer.counts().rebases == 1));
        sim.run(100);
        for pause in [5_000 * MS, 70_000 * MS] {
            let (counts, from) = (sim.pacer.counts(), sim.starts.len());
            sim.after_idle(pause);
            sim.run(60);
            assert_eq!(sim.pacer.counts().probes, counts.probes, "{pause} ns pause");
            let repeats = sim.starts[from + 1..]
                .windows(2)
                .filter(|pair| pair[1].target_ns - pair[0].target_ns > t)
                .count();
            assert_eq!(repeats, 0, "{pause} ns pause");
        }
        let rechecks = sim.pacer.counts().rechecks;
        sim.run((RECHECK_FIRST_GAP_NS + 500 * MS) / t);
        assert_eq!(sim.pacer.counts().rechecks, rechecks + 1);
    }

    /// A recheck dropped on a frame after idle tested nothing: it stays
    /// armed (its verdict comes only from the readings after its skip is
    /// applied).
    #[test]
    fn a_recheck_dropped_after_idle_stays_armed() {
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += DELL.period_ns;
        assert!(sim.run_until(1_000, |sim| sim.pacer.counts().rebases == 1));
        sim.stop = Some(|pacer| pacer.probe_due == Some(ProbeKind::Recheck));
        sim.run(2_000);
        assert!(sim.stopped, "a recheck due");
        sim.stop = None;
        sim.stopped = false;
        // Nothing asks for a frame in the pause: the next one is planned
        // after it.
        sim.pacer.plan = None;
        let dropped = sim.pacer.counts().dropped_after_idle;
        sim.after_idle(1_000 * MS);
        assert_eq!(sim.pacer.probe_due, None);
        assert_eq!(sim.pacer.counts().dropped_after_idle, dropped + 1);
        assert_eq!(sim.pacer.recheck, Some(Recheck::ARMED));
    }

    // F-1078 F-A and F-B: a full-screen lowering to 0 kept alive through
    // E's climb, and a recheck at a lowest of 1 and a keep-alive led no
    // deeper than a direct path needs.

    /// The G-time of an entry's frames before the move into full screen
    /// that anchors E at `anchor`: E's first warm plan anchors at
    /// [`PACED_RESERVE_START`] less the median of the newest eight G-times.
    /// At least 10 us.
    fn start_gpu_for(anchor: i64) -> u64 {
        let gpu = (PACED_RESERVE_START.as_nanos() as i64 - anchor).max(10 * US as i64);
        u64::try_from(gpu).expect("positive")
    }

    /// [`direct`] with E anchored at `anchor`: every frame before the move
    /// into full screen takes [`start_gpu_for`] of `anchor`.
    fn direct_anchored(seed: u64, path: PacePath, anchor: i64) -> Sim {
        let mut sim = direct(seed, path);
        sim.gpu = vec![
            (0, start_gpu_for(anchor)),
            (ENTRY_SPIKE.0, ENTRY_SPIKE.2),
            (ENTRY_SPIKE.1, DIRECT_GPU),
        ];
        sim
    }

    /// [`direct_anchored`] on the path `need`, with E standing at most half a
    /// step above `at_move`, and less than a step and a half under it, as
    /// the frames move into full screen
    /// ([`ENTRY_FRAMES`]): the window's E at 0.5 s (B-full-08 -0.60 ms,
    /// B-full-28 -0.79 ms, each within 0.05 ms of its E at the lowering).
    /// The composited entry's frames land a refresh past the startup's
    /// floor while E is under their need, and each two step E up: from a
    /// first warm plan at -1.0 ms, E stands at about -0.3 ms at the move
    /// ([`direct_anchor_probe`]). So the first warm plan's anchor is found
    /// by a search down from `at_move`, 10 us at a time.
    fn direct_entered(seed: u64, path: PacePath, need: fn(u64) -> i64, at_move: i64) -> Sim {
        let half = PACED_MARGIN_STEP_UP.as_nanos() as i64 / 2;
        let entered = |anchor: i64| {
            let mut sim = direct_anchored(seed, path, anchor);
            sim.need_of = Some(need);
            sim
        };
        let mut anchor = at_move;
        loop {
            let mut sim = entered(anchor);
            sim.run(ENTRY_FRAMES);
            let e = sim.pacer.reserve().reserve_ns().expect("E by the move");
            if e <= at_move + half {
                assert!(e > at_move - 3 * half, "E {e} at the move for {at_move}");
                return entered(anchor);
            }
            anchor -= 10 * US as i64;
            assert!(anchor > at_move - 3 * MS as i64, "no anchor for {at_move}");
        }
    }

    /// E's anchor drawn for `seed`, from -1.2 to +1.5 ms: the spread of the
    /// full-screen anchors in the 2026-12-11 and 12-16 runs (-1.1 to +1.5).
    fn drawn_anchor(seed: u64) -> i64 {
        let coin = shallow_coin(seed, u64::MAX, false) as i64;
        -1_200 * US as i64 + coin * 2_700 * US as i64 / 1_000
    }

    /// Frame by frame to the first frame started with the floor at 0:
    /// (that frame, its target from the first frame's).
    fn run_to_low(sim: &mut Sim, e: &mut Vec<Option<i64>>) -> (usize, u64) {
        while first_low(sim).is_none() {
            assert!(sim.starts.len() < 1_000, "no floor 0 by frame 1000");
            sim.run(1);
            e.push(sim.pacer.reserve().reserve_ns());
        }
        first_low(sim).expect("floor 0")
    }

    /// The first frame from `from` on started with the floor not at 0, and
    /// its target from the first frame's.
    fn back_above_0(sim: &Sim, from: usize) -> Option<(usize, u64)> {
        let first = sim.starts[0].target_ns;
        (from..sim.floors.len())
            .find(|&id| sim.floors[id] != Some(0))
            .map(|id| (id, sim.starts[id].target_ns - first))
    }

    /// A direct path's frames land at 0 with E at `need` after the move
    /// into full screen ([`ENTRY_FRAMES`]), composited two refreshes deeper
    /// before it.
    const fn entry_need(id: u64, need: i64) -> i64 {
        let composited = if id < ENTRY_FRAMES {
            2 * PANEL.period_ns as i64
        } else {
            0
        };
        composited + need
    }

    /// T7's path: at 0 with E at 1.7 ms, about the window's B-08 hold
    /// (1.65 ms).
    fn need_1700(id: u64) -> i64 {
        entry_need(id, 1_700 * US as i64)
    }

    /// T9's path: at 0 with E at 1.2 ms.
    fn need_1200(id: u64) -> i64 {
        entry_need(id, 1_200 * US as i64)
    }

    /// A composited full-screen path one refresh deep: at 0 only with a GPU
    /// end 3.3 ms before the target (the window's B-04 and B-36, whose
    /// frames first landed at 0 at 3.25 ms).
    fn need_3300(id: u64) -> i64 {
        entry_need(id, 3_300 * US as i64)
    }

    /// The anchor model's read: E after the first warm plan against the
    /// anchor asked for, and where the floor goes. A probe.
    #[test]
    #[ignore = "a probe: prints E's anchor against the one asked for"]
    fn direct_anchor_probe() {
        for anchor_us in [-1_200_i64, -1_000, -600, 0, 600, 1_000, 1_500] {
            let mut sim = direct_anchored(0, FULL, anchor_us * US as i64);
            let mut e = Vec::new();
            run_to(&mut sim, 3_000 * MS, &mut e);
            let first = e.iter().position(Option::is_some);
            println!(
                "anchor {anchor_us} us: first E at frame {first:?} {:?}, at 62 {:?}, at 130 {:?}, \
                 floor at 130 {:?}, t_low {:?}",
                first.map(|id| e[id]),
                e.get(62),
                e.get(130),
                sim.floors.get(130),
                first_low(&sim).map(|(_, t)| t as f64 / 1e9)
            );
        }
    }

    /// F-1078 F-A (T7). A direct entry with E at -1.0 ms at the move into
    /// full screen ([`direct_entered`]), on a path whose frames land at 0
    /// only with E at 1.7 ms. C4's recheck
    /// lowers the floor to 0 with E at its lower bound, and E then climbs
    /// about 2.6 ms, a step for each two misses, for over a second; the
    /// floor window would age the recheck's depth-0 reading out a second
    /// after it, and the floor go back to 1 for a second climb there (the
    /// window's B-08 and B-28, at +1.08 s). The lowering's keep-alives hold
    /// floor 0 through the climb: floor 0 by 3 s, never above 0 to 15 s,
    /// at most 3 keep-alives, at most 65 refreshes repeated from t_low -
    /// 0.1 s to t_low + 3 s.
    #[test]
    fn a_full_screen_lowering_to_0_holds_through_es_climb() {
        // E at -1.0 ms at the move (was: E's first warm plan at -1.0 ms,
        // `direct_anchored`, which the entry stepped up to -0.35 ms by the
        // lowering, above this test's -0.6 ms).
        let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
        let mut e = Vec::new();
        let (low, t_low) = run_to_low(&mut sim, &mut e);
        run_to(&mut sim, 15_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        let case = format!("t_low {t_low}, E at it {:?}: {counts:?}", e[low]);
        assert!(t_low <= 3_000 * MS, "floor 0 by 3 s: {case}");
        assert!(
            e[low].is_some_and(|e| e <= -600 * US as i64),
            "lowered with E at -0.6 ms or below: {case}"
        );
        assert_eq!(back_above_0(&sim, low), None, "never above 0: {case}");
        assert!(
            (1..=3).contains(&counts.keep_alives),
            "1 to 3 keep-alives: {case}"
        );
        assert_eq!(counts.keep_alive_deep, 0, "{case}");
        let from = frame_at(&sim, t_low.saturating_sub(100 * MS)).min(low);
        let to = frame_at(&sim, t_low + 3_000 * MS);
        let repeats: u64 = sim.frame_glass[from..to]
            .windows(2)
            .map(|pair| {
                let gap = pair[1].expect("a glass") - pair[0].expect("a glass");
                (gap + sim.period / 2) / sim.period - 1
            })
            .sum();
        assert!(repeats <= 65, "{repeats} refreshes repeated: {case}");
        assert_eq!(sim.pacer.base, Some(0), "{case}");
        assert_eq!(sim.pacer.lowered_from, None, "confirmed: {case}");
        assert_eq!(sim.pacer.keep_alive_e, None, "disarmed: {case}");
        if let Err(fall) = e_falls_by_steps(&e) {
            panic!("E fell by more than a step: {fall}: {case}");
        }
    }

    /// F-1078 F-B (T8). A composited full-screen path one refresh deep
    /// ([`need_3300`]): C4's recheck of its lowest of 1 leads its frames as
    /// a direct path needs, G-hat and a third of a refresh, where they
    /// land a refresh deep, and reads the lowest unchanged. Led at the
    /// ceiling, they landed at 0, the floor went to 0, and the frames at
    /// their own lead pumped E up for a climb they could not hold (the
    /// window's B-04 and B-36: 177 and 217 repeats). Never at 0, and from
    /// the move into full screen E never climbs by more than a step, at any
    /// anchor.
    #[test]
    fn a_composited_path_a_refresh_deep_is_not_lowered_to_0() {
        let step = PACED_MARGIN_STEP_UP.as_nanos() as i64;
        for anchor in [-1_000_i64, 0, 1_000] {
            let mut sim = direct_anchored(0, FULL, anchor * US as i64);
            sim.need_of = Some(need_3300);
            let mut e = Vec::new();
            run_to(&mut sim, 15_000 * MS, &mut e);
            let counts = sim.pacer.counts();
            let case = format!("anchor {anchor} us: {counts:?}");
            assert_eq!(first_low(&sim), None, "never at 0: {case}");
            assert!(counts.full_screen_rechecks >= 1, "rechecked: {case}");
            // From the move into full screen, where C4 can act (was: from
            // frame 32). Before it, the composited entry's frames land a
            // refresh past the startup's floor and step E up on their own,
            // with C4 or without it.
            let climbed: i64 = e
                .windows(2)
                .skip(ENTRY_FRAMES as usize)
                .filter_map(|pair| match *pair {
                    [Some(before), Some(after)] if after > before => Some(after - before),
                    _ => None,
                })
                .sum();
            assert!(climbed <= step, "E climbed {climbed}: {case}");
        }
    }

    /// F-1078 F-A (T9), the trap. A lowering to 0 whose frames at their own
    /// lead land late while E stands still: from 0.3 s after it, every
    /// present call comes 1 ms late, so those frames are cost misses, which
    /// step no E, and a keep-alive, led 2.78 ms past G-hat, still lands at
    /// 0 (the window's A-full-03 and A-full-42 held floor 0 for 7 s with E
    /// frozen, kept by frames led at the ceiling, a refresh missed every
    /// third). The first keep-alive comes, E having climbed since the
    /// lowering; every skip's frame after it finds E where it was and is
    /// not led; the window ages out and the floor rises within 1.5 s of the
    /// trap.
    #[test]
    fn a_lowerings_keep_alives_stop_when_e_stands_still() {
        // E at -1.0 ms at the move (was: E's first warm plan, see T7).
        let mut sim = direct_entered(0, FULL, need_1200, -1_000 * US as i64);
        let mut e = Vec::new();
        let (low, t_low) = run_to_low(&mut sim, &mut e);
        run_to(&mut sim, t_low + 300 * MS, &mut e);
        let climbed = sim.pacer.reserve().reserve_ns().zip(e[low]);
        sim.call_late = 1_000 * US;
        run_to(&mut sim, t_low + 5_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        let case = format!("t_low {t_low}, E at it and at the trap {climbed:?}: {counts:?}");
        assert!(
            climbed.is_some_and(|(at_trap, at_low)| at_trap > at_low),
            "E climbed before the trap: {case}"
        );
        assert_eq!(counts.keep_alives, 1, "one keep-alive: {case}");
        let (_, back) = back_above_0(&sim, low).unwrap_or_else(|| panic!("stuck at 0: {case}"));
        assert!(
            back <= t_low + 1_800 * MS,
            "above 0 within 1.5 s of the trap: {back}: {case}"
        );
    }

    /// F-1078 F-A and F-B (T10). A path that turns composited, one refresh
    /// deep, 0.3 s into the climb ([`need_3300`] from there): the
    /// keep-alive, led as a direct path needs, lands a refresh deep; it
    /// renews nothing and refutes nothing, and the floor window ages the
    /// newest depth-0 reading out [`FLOOR_SPAN`] after it, raising the
    /// floor then. Each keep-alive is counted deep. The turn runs at four
    /// offsets, 0.29 to 0.32 s (was: 0.3 s only); none of them puts a
    /// keep-alive's reading on the window's edge, where its own reading ages
    /// the window out (round 2: since the room fix the keep-alives come at
    /// half the span), so T16 pins the count on the reading and T17 the
    /// judge's call there.
    #[test]
    fn a_keep_alive_landing_deep_renews_and_refutes_nothing() {
        for turn in [290, 300, 310, 320] {
            // E at -1.0 ms at the move (was: E's first warm plan, see T7).
            let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
            let mut e = Vec::new();
            let (low, t_low) = run_to_low(&mut sim, &mut e);
            run_to(&mut sim, t_low + turn * MS, &mut e);
            sim.need_of = Some(need_3300);
            let turned = sim.readings.len();
            run_to(&mut sim, t_low + 3_000 * MS, &mut e);
            // The frames in flight at the end are read, none started: a
            // keep-alive started last is judged too.
            if let Some(due) = sim.queue.iter().map(|&(due, _, _)| due).max() {
                sim.deliver(due);
            }
            let counts = sim.pacer.counts();
            let case = format!("turn {turn} ms, t_low {t_low}: {counts:?}");
            assert!(counts.keep_alives >= 1, "{case}");
            assert_eq!(counts.keep_alive_deep, counts.keep_alives, "{case}");
            let newest_0 = (0..turned)
                .rev()
                .find(|&id| sim.readings[id].late <= 0)
                .map(|id| sim.glasses[id])
                .unwrap_or_else(|| panic!("no depth-0 reading: {case}"));
            let rose = (turned..sim.readings.len())
                .find(|&id| sim.readings[id].floor > 0)
                .map(|id| sim.glasses[id])
                .unwrap_or_else(|| panic!("never rose: {case}"));
            let span = FLOOR_SPAN.as_nanos() as u64;
            assert!(
                (span..span + 4 * sim.period).contains(&(rose - newest_0)),
                "the floor rose {} after the newest depth-0 reading: {case}",
                rose - newest_0
            );
            assert!(back_above_0(&sim, low).is_some(), "{case}");
        }
    }

    /// T13's paths past T7's: at 0 with E at 2.0 to 2.7 ms, under the
    /// keep-alive's 2.78 ms on the panel.
    fn need_2000(id: u64) -> i64 {
        entry_need(id, 2_000 * US as i64)
    }

    fn need_2300(id: u64) -> i64 {
        entry_need(id, 2_300 * US as i64)
    }

    fn need_2600(id: u64) -> i64 {
        entry_need(id, 2_600 * US as i64)
    }

    fn need_2700(id: u64) -> i64 {
        entry_need(id, 2_700 * US as i64)
    }

    /// The refreshes repeated on the glass from frame `from` to `to`.
    fn repeated(sim: &Sim, from: usize, to: usize) -> u64 {
        sim.frame_glass[from..to.min(sim.frame_glass.len())]
            .windows(2)
            .map(|pair| {
                let gap = pair[1].expect("a glass") - pair[0].expect("a glass");
                (gap + sim.period / 2) / sim.period - 1
            })
            .sum()
    }

    /// The most keep-alives a lowering with E at `e_low` can take on `sim`'s
    /// display: one a step of E, until E reaches a third of the refresh
    /// ([`Pacer::keep_alive_due`]).
    fn keep_alive_bound(sim: &Sim, e_low: i64) -> u64 {
        let step = PACED_MARGIN_STEP_UP.as_nanos() as i64;
        u64::try_from((sim.period as i64 / 3 - e_low).div_euclid(step)).unwrap_or(0)
    }

    /// F-1078 round 2 (T13, the manager's case (2) of 2026-12-17, and the
    /// cap council's record). A lowering made with E low on a path that
    /// holds 0 once E reaches its need, from 1.2 to 2.6 ms and at 2.7 ms,
    /// 0.08 ms under the keep-alive's lead, E at the move from -1.0 to
    /// -0.65 ms: E climbs at its own pace, and the lowering is kept and
    /// confirmed with at most three keep-alives (2.3 ms takes three from
    /// -1.0 ms and two from -0.8 and -0.65 ms; 2.6 and 2.7 ms take three),
    /// within the bound ([`keep_alive_bound`], printed). (Round 3, both
    /// round-2 reviews: 2.7 ms was held to the bound alone, 34 to 37.) (The
    /// council's climb on a 75 or 60 Hz grid needs a direct
    /// entry on another display, a harness change: F-1135's fixtures.)
    #[test]
    fn a_stable_lowering_to_0_takes_at_most_three_keep_alives() {
        let needs: [(&str, Need); 6] = [
            ("1.2", need_1200),
            ("1.7", need_1700),
            ("2.0", need_2000),
            ("2.3", need_2300),
            ("2.6", need_2600),
            ("2.7", need_2700),
        ];
        for (name, need) in needs {
            for at_move in [-1_000, -800, -650] {
                let mut sim = direct_entered(0, FULL, need, at_move * US as i64);
                let mut e = Vec::new();
                let (low, t_low) = run_to_low(&mut sim, &mut e);
                // (was: lowest_confirms == 1, which counted the startup's.)
                let confirms = sim.pacer.counts().lowest_confirms;
                run_to(&mut sim, 15_000 * MS, &mut e);
                let counts = sim.pacer.counts();
                let e_low = e[low].expect("E at the lowering");
                let bound = keep_alive_bound(&sim, e_low);
                let case = format!(
                    "need {name} ms, E {at_move} us at the move, E {e_low} at the lowering, \
                     t_low {t_low}: {counts:?}"
                );
                assert!(
                    counts.keep_alives <= 3.min(bound),
                    "at most 3, the bound {bound}: {case}"
                );
                assert_eq!(counts.keep_alive_deep, 0, "{case}");
                assert_eq!(back_above_0(&sim, low), None, "never above 0: {case}");
                assert_eq!(counts.lowest_confirms, confirms + 1, "confirmed: {case}");
                assert_eq!(sim.pacer.lowered_from, None, "{case}");
                println!(
                    "need {name} ms, E {at_move} us at the move: t_low {:.2} s, keep-alives {} \
                     (bound {bound}), repeated from the lowering {}",
                    t_low as f64 / 1e9,
                    counts.keep_alives,
                    repeated(&sim, low, sim.frame_glass.len())
                );
            }
        }
    }

    /// A creep's present calls (T12): most late past the call slack, cost
    /// misses E does not answer ([`crate::PACED_CALL_SLACK`]), the first
    /// eight of every 120 on time, whose reserve misses step E up a few at
    /// a time, about two steps a second at floor 0.
    fn creep_8_in_120(id: u64) -> u64 {
        if id % 120 < 8 { 0 } else { 400 * US }
    }

    /// [`creep_8_in_120`] with twelve on time: about 2.5 steps a second.
    fn creep_12_in_120(id: u64) -> u64 {
        if id % 120 < 12 { 0 } else { 400 * US }
    }

    /// F-1078 round 2 (T12, the manager's case (1) of 2026-12-17, and the
    /// cap council's pin). T7's lowering, after which most present calls
    /// come late ([`creep_8_in_120`], [`creep_12_in_120`]): the frames at
    /// their own lead land a refresh late, most as cost misses, and E
    /// creeps. Each step lets a keep-alive renew the window, so floor 0
    /// holds, about one refresh in three repeated, until E reaches the
    /// path's need (1.7 ms) and the lowering is confirmed: from the
    /// lowering, 13.6 s and 539 refreshes repeated over 30 s at 8 of 120,
    /// 10.6 s and 419 at 12 of 120, at most a keep-alive a step of E. A
    /// cap of four keep-alives a lowering was tried and dropped (it split
    /// the climb: 618 and 502 repeated, confirmed at about 31.9 and 22.3 s).
    #[test]
    fn a_creeping_e_holds_a_lowering_to_0_until_e_reaches_the_need() {
        let need = 1_700 * US as i64;
        let cases: [(&str, Late, u64, u64); 2] = [
            ("8 of 120", creep_8_in_120, 560, 14_500 * MS),
            ("12 of 120", creep_12_in_120, 440, 11_500 * MS),
        ];
        for (name, creep, most_repeated, last_step_by) in cases {
            let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
            let mut e = Vec::new();
            let (low, t_low) = run_to_low(&mut sim, &mut e);
            let confirms = sim.pacer.counts().lowest_confirms;
            sim.call_late_of = Some(creep);
            let first = sim.starts[0].target_ns;
            let mut at_need_keep_alives = 0;
            while sim.starts.last().expect("a frame").target_ns < first + t_low + 30_000 * MS {
                let before = sim.pacer.counts().keep_alives;
                let e_before = sim.pacer.reserve().reserve_ns();
                sim.run(1);
                e.push(sim.pacer.reserve().reserve_ns());
                if sim.pacer.counts().keep_alives > before && e_before.is_some_and(|e| e >= need) {
                    at_need_keep_alives += 1;
                }
            }
            let counts = sim.pacer.counts();
            let ups: Vec<usize> = (low + 1..e.len()).filter(|&id| e[id] > e[id - 1]).collect();
            let at = |id: usize| sim.starts[id].target_ns - first - t_low;
            let last_step = ups.last().map_or(0, |&id| at(id));
            let reached = (low..e.len())
                .find(|&id| e[id].is_some_and(|e| e >= need))
                .unwrap_or(e.len());
            let repeats = repeated(&sim, low, sim.frame_glass.len());
            let after_need = repeated(&sim, reached, sim.frame_glass.len());
            let case = format!(
                "{name}: E {} steps, the last {last_step} after the lowering, {repeats} repeated \
                 ({after_need} after E reached the need): {counts:?}",
                ups.len()
            );
            println!("{case}");
            assert!(ups.len() >= 25, "E crept: {case}");
            assert_eq!(back_above_0(&sim, low), None, "never above 0: {case}");
            assert_eq!(counts.lowest_confirms, confirms + 1, "confirmed: {case}");
            assert!(counts.keep_alives <= ups.len() as u64, "{case}");
            assert_eq!(counts.keep_alive_deep, 0, "{case}");
            assert_eq!(at_need_keep_alives, 0, "none with E at the need: {case}");
            assert_eq!(
                counts.floor_late_rises, 0,
                "no floor-0 late rise on T12: {case}"
            );
            assert!(repeats <= most_repeated, "{case}");
            assert!(last_step <= last_step_by, "{case}");
            assert!(after_need <= 2, "{case}");
        }
    }

    /// F-1103's runs (the cap council, 2026-12-17), each from T7's lowering
    /// with most present calls late, on so few on time that E never steps:
    /// 3 or 6 of 120 on time, floor 0 for 1.02 s (40 refreshes repeated)
    /// or 1.72 s (68) each lowering, lowered again every 5.88 s or 6.59 s
    /// (the plain recheck the settle arms, not C4's full-screen one, by the
    /// code); 6 of 60, floor 0 for the whole 30 s, 1187 refreshes repeated,
    /// with no keep-alive and E frozen. Printed: each run's floor-0
    /// stretches, how the reserve read its frames, and the counters that
    /// say which mechanism holds the floor (rise checks, rebases,
    /// rechecks). A probe: F-1103 turns it into a pin.
    #[test]
    #[ignore = "a probe for F-1103: prints the stuck-late and re-lowering runs"]
    fn stuck_late_and_relowering_probe() {
        fn three_in_120(id: u64) -> u64 {
            if id % 120 < 3 { 0 } else { 400 * US }
        }
        fn six_in_120(id: u64) -> u64 {
            if id % 120 < 6 { 0 } else { 400 * US }
        }
        fn six_in_60(id: u64) -> u64 {
            if id % 60 < 6 { 0 } else { 400 * US }
        }
        let runs: [(&str, Late); 3] = [
            ("3 of 120", three_in_120),
            ("6 of 120", six_in_120),
            ("6 of 60", six_in_60),
        ];
        for (name, creep) in runs {
            let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
            let mut e = Vec::new();
            let (low, t_low) = run_to_low(&mut sim, &mut e);
            let read_from = sim.readings.len();
            let at_low = sim.pacer.counts();
            sim.call_late_of = Some(creep);
            run_to(&mut sim, t_low + 30_000 * MS, &mut e);
            let first = sim.starts[0].target_ns;
            let counts = sim.pacer.counts();
            let mut stretches = Vec::new();
            let mut from: Option<usize> = None;
            for id in low..=sim.floors.len() {
                let at_0 = sim.floors.get(id) == Some(&Some(0));
                match (at_0, from) {
                    (true, None) => from = Some(id),
                    (false, Some(start)) => {
                        let to = id.min(sim.starts.len() - 1);
                        stretches.push(format!(
                            "{:.2}+{:.2}s rep {}",
                            (sim.starts[start].target_ns - first) as f64 / 1e9,
                            (sim.starts[to].target_ns - sim.starts[start].target_ns) as f64 / 1e9,
                            repeated(&sim, start, to)
                        ));
                        from = None;
                    }
                    _ => {}
                }
            }
            let mut landings = std::collections::BTreeMap::new();
            for reading in &sim.readings[read_from..] {
                *landings
                    .entry(format!("{:?}@{}", reading.landing, reading.late))
                    .or_insert(0_u32) += 1;
            }
            println!(
                "{name}: t_low {:.2} s, E {:?} to {:?}, {} repeated from the lowering",
                t_low as f64 / 1e9,
                e[low],
                e.last().copied().flatten(),
                repeated(&sim, low, sim.frame_glass.len())
            );
            println!(
                "  floor-0 stretches (from the first frame): {}",
                stretches.join(", ")
            );
            println!("  landings: {landings:?}");
            println!(
                "  since the lowering: rise checks {} (kept {}, proven {}, deep {}), rebases {}, \
                 rechecks {}, full-screen rechecks {}, lowest restores {}, confirms {}, \
                 keep-alives {}, floor rises {}, skips {}",
                counts.rise_checks - at_low.rise_checks,
                counts.rise_checks_kept - at_low.rise_checks_kept,
                counts.rise_checks_proven - at_low.rise_checks_proven,
                counts.rise_checks_deep - at_low.rise_checks_deep,
                counts.rebases - at_low.rebases,
                counts.rechecks - at_low.rechecks,
                counts.full_screen_rechecks - at_low.full_screen_rechecks,
                counts.lowest_restores - at_low.lowest_restores,
                counts.lowest_confirms - at_low.lowest_confirms,
                counts.keep_alives - at_low.keep_alives,
                counts.floor_rises - at_low.floor_rises,
                counts.skips - at_low.skips
            );
        }
    }

    /// Collect `(start_target_ns, end_target_ns, repeats)` for every floor-0
    /// stretch from frame `low` onward.
    fn floor0_stretches(sim: &Sim, low: usize) -> Vec<(u64, u64, u64)> {
        let mut stretches = Vec::new();
        let mut from: Option<usize> = None;
        for id in low..=sim.floors.len() {
            let at_0 = sim.floors.get(id) == Some(&Some(0));
            match (at_0, from) {
                (true, None) => from = Some(id),
                (false, Some(start)) => {
                    let to = id.min(sim.starts.len() - 1);
                    stretches.push((
                        sim.starts[start].target_ns,
                        sim.starts[to].target_ns,
                        repeated(sim, start, to),
                    ));
                    from = None;
                }
                _ => {}
            }
        }
        stretches
    }

    /// Pinned 3-of-120 and 6-of-120 re-lowering runs: when a lowering to 0
    /// fails to confirm and the ladder settles back at the prior lowest, the
    /// recheck wait doubles (`4 -> 8 -> 16 s`) instead of resetting to 4 s on
    /// every rebase.
    #[test]
    fn relowering_backs_off_under_three_and_six_of_120() {
        fn three_in_120(id: u64) -> u64 {
            if id % 120 < 3 { 0 } else { 400 * US }
        }
        fn six_in_120(id: u64) -> u64 {
            if id % 120 < 6 { 0 } else { 400 * US }
        }
        for (name, creep) in [
            ("3 of 120", three_in_120 as Late),
            ("6 of 120", six_in_120 as Late),
        ] {
            let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
            let mut e = Vec::new();
            let (low, t_low) = run_to_low(&mut sim, &mut e);
            let at_low = sim.pacer.counts();
            sim.call_late_of = Some(creep);
            run_to(&mut sim, t_low + 30_000 * MS, &mut e);
            let counts = sim.pacer.counts();
            let stretches = floor0_stretches(&sim, low);
            let case = format!("{name}: stretches {stretches:?}, counts {counts:?}");
            assert!(
                stretches.len() <= 3,
                "backoff bounds lowerings to <= 3 in 30 s: {case}"
            );
            assert!(
                stretches.iter().all(|&(s, end, _)| end - s <= 2_500 * MS),
                "no stuck floor-0 stretch: {case}"
            );
            assert!(
                counts.rechecks - at_low.rechecks <= 2,
                "recheck count bounded by doubling backoff: {case}"
            );
            if stretches.len() == 3 {
                let gap1 = stretches[1].0 - stretches[0].1;
                let gap2 = stretches[2].0 - stretches[1].1;
                assert!(
                    gap2 > gap1 + 3_000 * MS,
                    "second wait doubled ({gap1} -> {gap2}): {case}"
                );
            }
        }
    }

    /// Pinned 6-of-60 stuck-late run: without the stalled-check guard, kept
    /// rise checks hold floor 0 for the full 30 s with E frozen (`1186`
    /// repeated). With the guard, the second kept check raises floor 0 back to
    /// 1 and `restore_lowest` doubles the recheck wait (`4 -> 8 -> 16 s`).
    #[test]
    fn six_of_sixty_breaks_stuck_late_loop_and_backs_off() {
        fn six_in_60(id: u64) -> u64 {
            if id % 60 < 6 { 0 } else { 400 * US }
        }
        let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
        let mut e = Vec::new();
        let (low, t_low) = run_to_low(&mut sim, &mut e);
        let at_low = sim.pacer.counts();
        sim.call_late_of = Some(six_in_60);
        run_to(&mut sim, t_low + 30_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        let stretches = floor0_stretches(&sim, low);
        let total_repeats = repeated(&sim, low, sim.frame_glass.len());
        let case = format!("6 of 60: stretches {stretches:?}, repeats {total_repeats}, {counts:?}");
        assert!(
            counts.rise_checks_stalled - at_low.rise_checks_stalled >= 1,
            "stalled rise check must break the loop: {case}"
        );
        assert!(
            counts.lowest_restores - at_low.lowest_restores >= 1,
            "lowest must be restored: {case}"
        );
        assert!(
            stretches.len() <= 3,
            "re-lowering backoff bounds stretches to <= 3 in 30 s: {case}"
        );
        assert!(
            stretches.iter().all(|&(s, end, _)| end - s <= 1_500 * MS),
            "every floor-0 stretch exits quickly: {case}"
        );
        assert!(total_repeats < 300, "far fewer than 1186 repeats: {case}");
        if stretches.len() == 3 {
            let gap1 = stretches[1].0 - stretches[0].1;
            let gap2 = stretches[2].0 - stretches[1].1;
            assert!(
                gap2 > gap1 + 3_000 * MS,
                "restore backoff doubled wait ({gap1} -> {gap2}): {case}"
            );
        }
    }

    /// D1: on a lowering to floor 0 with E low and half-refresh landings (first
    /// late landing forced onto `+T/2 - 500 ns`, plus 5% ongoing rate), the
    /// on-grid phase guard prevents learning the `+T/2` phase. Late frames
    /// still read as reserve misses, E climbs to the path's need, floor 0
    /// holds and confirms, and neither the stalled-check guard nor the
    /// clean-suspect counter triggers.
    #[test]
    fn d1_half_refresh_landing_does_not_poison_phase() {
        let need = 1_700 * US as i64;
        let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
        let mut e = Vec::new();
        let (low, t_low) = run_to_low(&mut sim, &mut e);
        let confirms = sim.pacer.counts().lowest_confirms;
        sim.half_refresh_next = true;
        sim.half_refresh_permille = 50;
        run_to(&mut sim, t_low + 15_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        let e_end = sim.pacer.reserve().reserve_ns();
        let case = format!("D1: E {e_end:?}, {counts:?}");
        assert!(
            !sim.half_refresh_next,
            "forced half-refresh landing must have fired: {case}"
        );
        assert_eq!(
            counts.suspects_read_clean, 0,
            "no off-grid clean suspects: {case}"
        );
        assert_eq!(
            counts.rise_checks_stalled, 0,
            "no stalled checks needed: {case}"
        );
        assert_eq!(
            back_above_0(&sim, low),
            None,
            "floor 0 held cleanly: {case}"
        );
        assert_eq!(
            counts.lowest_confirms,
            confirms + 1,
            "floor 0 confirmed: {case}"
        );
        assert!(
            e_end.is_some_and(|e| e >= need),
            "E climbed to need {need}: {case}"
        );
    }

    /// D2: bypassing the on-grid phase guard by seeding an off-grid `+T/2`
    /// phase directly at floor 0 with E low, the stalled-check guard breaks
    /// the loop within 250 ms, increments both `suspects_read_clean` and
    /// `rise_checks_stalled`, forgets the poisoned phase on the floor rise,
    /// and subsequent recovery climbs E cleanly and confirms floor 0.
    #[test]
    fn d2_stalled_rise_check_breaks_off_grid_phase_loop() {
        let need = 1_700 * US as i64;
        let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
        let mut e = Vec::new();
        let (_, t_low) = run_to_low(&mut sim, &mut e);
        let poisoned_at = sim.now;
        sim.pacer
            .reserve
            .force_phase_ns((PANEL.period_ns / 2 - 500) as i64);
        let at_low = sim.pacer.counts();
        sim.stop = Some(|pacer| pacer.floor() != Some(0));
        sim.run(200);
        let rose_counts = sim.pacer.counts();
        let floor_after_rise = sim.pacer.floor();
        let phase_after_rise = sim.pacer.reserve.phase_ns();
        let elapsed = sim.now.saturating_sub(poisoned_at);
        let case = format!(
            "D2 at rise: floor {floor_after_rise:?}, elapsed {elapsed} ns, phase {phase_after_rise:?}, {rose_counts:?}"
        );
        assert!(sim.stopped, "must leave floor 0: {case}");
        assert_eq!(floor_after_rise, Some(1), "floor rose to 1: {case}");
        assert!(
            rose_counts.suspects_read_clean - at_low.suspects_read_clean >= 1,
            "must count clean-read late suspect: {case}"
        );
        assert!(
            rose_counts.rise_checks_stalled - at_low.rise_checks_stalled >= 1,
            "stalled-check guard must fire: {case}"
        );
        assert!(
            elapsed <= 250 * MS,
            "exited off-grid loop in {elapsed} ns (limit 250 ms): {case}"
        );
        assert_eq!(
            phase_after_rise, None,
            "floor rise must forget the poisoned phase: {case}"
        );
        // Continue running: after the backoff recheck re-lowers to 0, the
        // phase relearns on-grid, E climbs, and floor 0 confirms.
        sim.stop = None;
        sim.stopped = false;
        let confirms = sim.pacer.counts().lowest_confirms;
        run_to(&mut sim, t_low + 15_000 * MS, &mut e);
        let end_counts = sim.pacer.counts();
        assert_eq!(
            end_counts.lowest_confirms,
            confirms + 1,
            "recovered and confirmed floor 0: {end_counts:?}"
        );
        assert!(
            sim.pacer.reserve().reserve_ns().is_some_and(|e| e >= need),
            "E climbed after recovery: {:?}, {end_counts:?}",
            sim.pacer.reserve().reserve_ns()
        );
    }

    /// D3: a sustained real `+T/2` display refresh lattice shift is followed
    /// cleanly both during a steady floor-0 stream (phase already learned) and
    /// right after a floor change (phase unlearned).
    #[test]
    fn d3_sustained_half_refresh_grid_shift_is_followed() {
        let shift = (PANEL.period_ns / 2) as i64;
        // Subcase 1: steady confirmed floor 0, then sustained +T/2 grid shift.
        let mut sim = direct_entered(0, FULL, need_1200, 1_500 * US as i64);
        let mut e = Vec::new();
        let (_, t_low) = run_to_low(&mut sim, &mut e);
        run_to(&mut sim, t_low + 3_000 * MS, &mut e);
        assert_eq!(sim.pacer.floor(), Some(0));
        assert_eq!(sim.pacer.lowered_from, None, "confirmed before shift");
        let shift_frame = sim.frames + 5;
        sim.grid_shift_at = Some((shift_frame, shift));
        let before = sim.pacer.counts();
        run_to(&mut sim, t_low + 8_000 * MS, &mut e);
        let after = sim.pacer.counts();
        assert_eq!(
            sim.pacer.floor(),
            Some(0),
            "steady shift kept floor 0: {after:?}"
        );
        assert_eq!(
            after.rise_checks_stalled - before.rise_checks_stalled,
            0,
            "no false stalled rise on steady shift: {after:?}"
        );
        assert_eq!(
            after.floor_late_rises - before.floor_late_rises,
            0,
            "no false late rise on steady shift: {after:?}"
        );
        assert!(
            sim.last_late(30).iter().all(|&late| late == 0),
            "settled on-time on shifted grid: {:?}",
            sim.last_late(30)
        );

        // Subcase 2: sustained +T/2 grid shift right at a floor change
        // (phase_ns == None). Frame 1 lands off the old target, anchor shifts
        // to the new lattice, and subsequent frames land on-grid and learn the
        // phase cleanly.
        let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
        let mut e = Vec::new();
        let (_, t_low) = run_to_low(&mut sim, &mut e);
        let confirms = sim.pacer.counts().lowest_confirms;
        sim.grid_shift_at = Some((sim.frames, shift));
        run_to(&mut sim, t_low + 15_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        assert_eq!(
            sim.pacer.floor(),
            Some(0),
            "floor-change shift held 0: {counts:?}"
        );
        assert_eq!(
            counts.lowest_confirms,
            confirms + 1,
            "floor-change shift confirmed: {counts:?}"
        );
        assert!(
            sim.pacer.reserve.phase_ns().is_some(),
            "phase learned on shifted grid: {counts:?}"
        );
        assert_eq!(
            counts.rise_checks_stalled, 0,
            "no stalled check on sustained shift: {counts:?}"
        );
    }

    /// Negative control for the stalled-check guard: when a rise check stays
    /// at its floor and E steps up before the next rise check settles (even
    /// with no clean-frame recovery between), the second check stays at the
    /// floor instead of firing `rise_checks_stalled`. Only a subsequent kept
    /// check with E unchanged believes the rise.
    #[test]
    fn kept_rise_check_does_not_fire_when_e_stepped_up() {
        let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
        let mut e = Vec::new();
        let (_, _) = run_to_low(&mut sim, &mut e);
        // Seed off-grid phase so frames read Clean@1 (no clean frames at floor
        // 0 to clear kept_check, and E stays frozen unless we step it).
        sim.pacer
            .reserve
            .force_phase_ns((PANEL.period_ns / 2 - 500) as i64);
        let before = sim.pacer.counts();
        // Run until rise check #1 settles and stays at floor 0.
        sim.stop = Some(|pacer| pacer.counts().rise_checks_kept > 0 && pacer.kept_check.is_some());
        sim.run(100);
        assert!(
            sim.stopped,
            "first kept rise check: {:?}",
            sim.pacer.counts()
        );
        let after_first = sim.pacer.counts();
        assert_eq!(after_first.rise_checks_stalled, before.rise_checks_stalled);
        let (e1, _) = sim.pacer.kept_check.expect("kept_check armed");

        // Step E up directly (as a proven miss would) without clearing
        // kept_check, and run until rise check #2 settles.
        sim.pacer.reserve.proven_miss(Some(e1), sim.now);
        let e2 = sim.pacer.reserve().reserve_ns().expect("E after step");
        assert!(e2 > e1, "E stepped up: {e1} -> {e2}");
        sim.stop = Some(|pacer| pacer.counts().rise_checks_kept > 1 || pacer.floor() != Some(0));
        sim.stopped = false;
        sim.run(100);
        let after_second = sim.pacer.counts();
        assert_eq!(
            after_second.rise_checks_stalled, before.rise_checks_stalled,
            "second check must NOT stall-fire when E stepped up: {after_second:?}"
        );
        assert_eq!(
            after_second.rise_checks_kept,
            after_first.rise_checks_kept + 1,
            "second check stayed at floor: {after_second:?}"
        );
        assert_eq!(sim.pacer.floor(), Some(0));
        assert_eq!(sim.pacer.kept_check.map(|(e, _)| e), Some(e2));

        // Now with NO further E step, rise check #3 MUST fire the guard.
        sim.stop = Some(|pacer| pacer.counts().rise_checks_stalled > 0);
        sim.stopped = false;
        sim.run(100);
        assert!(
            sim.stopped,
            "third check with E unchanged must stall-fire: {:?}",
            sim.pacer.counts()
        );
        assert_eq!(sim.pacer.floor(), Some(1));
    }

    /// Condition 9.3 (frozen-E branch): at floor 0 with a high late-frame
    /// share (> 20%) where periodic on-time frames keep the floor window at 0
    /// and late frames are cost misses (so no rise checks ever run and E stays
    /// frozen), the floor-0 late-share guard raises floor 0 to 1 after
    /// `FLOOR0_LATE_FROZEN_SECS` (2 s).
    #[test]
    fn floor0_late_share_raises_when_e_is_frozen_without_rise_checks() {
        // Three on-time frames out of every eight ensure steady late==0
        // readings keep the floor window at 0, while the other five frames
        // land late as cost misses (> 50% late, zero rise checks, E frozen).
        fn five_of_eight_cost_late(id: u64) -> u64 {
            if id % 8 < 3 { 0 } else { 2_000 * US }
        }
        let mut sim = direct_entered(0, FULL, need_1200, 1_500 * US as i64);
        let mut e = Vec::new();
        let (_, t_low) = run_to_low(&mut sim, &mut e);
        run_to(&mut sim, t_low + 2_000 * MS, &mut e);
        assert_eq!(sim.pacer.floor(), Some(0));
        assert_eq!(sim.pacer.lowered_from, None, "confirmed floor 0");

        let before = sim.pacer.counts();
        let start_t = sim.now;
        sim.call_late_of = Some(five_of_eight_cost_late);
        sim.stop = Some(|pacer| pacer.floor() != Some(0));
        sim.run(600);
        let after = sim.pacer.counts();
        let elapsed = sim.now.saturating_sub(start_t);
        let case = format!(
            "frozen late share: floor {:?}, elapsed {elapsed} ns, {after:?}",
            sim.pacer.floor()
        );
        assert!(sim.stopped, "floor must rise from 0: {case}");
        assert_eq!(sim.pacer.floor(), Some(1), "floor rose to 1: {case}");
        assert_eq!(
            after.rise_checks - before.rise_checks,
            0,
            "no rise checks ran: {case}"
        );
        assert_eq!(
            after.floor_late_rises - before.floor_late_rises,
            1,
            "floor-0 late guard fired once: {case}"
        );
        assert!(
            (1_900 * MS..=2_600 * MS).contains(&elapsed),
            "raised around 2 s (got {elapsed} ns): {case}"
        );
    }

    /// Condition 9.3 (slow-creep cap branch): when E creeps slowly enough at
    /// floor 0 (stepping every ~1.5 s so `no_e_secs < 2`) that it would hold
    /// floor 0 over 20% late past `FLOOR0_LATE_CREEP_SECS` (16 s), the creep
    /// cap raises floor 0 to 1 at ~16 s instead of letting creep drag on.
    #[test]
    fn floor0_slow_creep_is_bounded_by_creep_cap() {
        let mut sim = direct_entered(0, FULL, need_2700, -1_000 * US as i64);
        let mut e = Vec::new();
        let (low, t_low) = run_to_low(&mut sim, &mut e);
        let at_low = sim.pacer.counts();
        let start_t = sim.now;
        sim.call_late_of = Some(creep_8_in_120);
        sim.stop = Some(|pacer| pacer.floor() != Some(0));
        let first = sim.starts[0].target_ns;
        while !sim.stopped
            && sim
                .starts
                .last()
                .is_none_or(|start| start.target_ns < first + t_low + 30_000 * MS)
        {
            sim.run(1);
            e.push(sim.pacer.reserve().reserve_ns());
        }
        let counts = sim.pacer.counts();
        let elapsed = sim.now.saturating_sub(start_t);
        let ups = (low + 1..e.len()).filter(|&id| e[id] > e[id - 1]).count();
        let case = format!(
            "slow creep: floor {:?}, elapsed {elapsed} ns, E steps {ups}, {counts:?}",
            sim.pacer.floor()
        );
        assert!(sim.stopped, "creep cap must raise floor 0: {case}");
        assert_eq!(sim.pacer.floor(), Some(1), "floor rose to 1: {case}");
        assert!(ups >= 20, "E was genuinely creeping (not frozen): {case}");
        assert_eq!(
            counts.floor_late_rises - at_low.floor_late_rises,
            1,
            "floor-0 creep cap fired: {case}"
        );
        assert!(
            (15_500 * MS..=17_500 * MS).contains(&elapsed),
            "creep cap fired around 16 s (got {elapsed} ns): {case}"
        );
    }

    /// F-1078 round 2 (T14, both council reviews). A present deadline's
    /// frame is solved again at each decide ([`Pacer::present_plan_of`]):
    /// woken for its keep-alive's start up to the start's tolerance late,
    /// it is still the keep-alive, led as deep as its room, and T7's
    /// lowering holds as on the plain path. Before, a wake 1 ns late left
    /// the keep-alive less room than its lead, and the frame waited again
    /// for its own start. Every frame after the lowering is asked for a
    /// deadline already past (the first target it can make, as plain
    /// demand) and woken 50 us late.
    #[test]
    fn a_present_deadlines_keep_alive_holds_through_a_late_wake() {
        let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
        let mut e = Vec::new();
        let (low, t_low) = run_to_low(&mut sim, &mut e);
        sim.present = Some(1);
        sim.wake_late = 50 * US;
        run_to(&mut sim, 15_000 * MS, &mut e);
        let counts = sim.pacer.counts();
        let case = format!(
            "t_low {t_low}, present waits {}: {counts:?}",
            sim.present_waits
        );
        assert!(sim.present_waits > 0, "{case}");
        assert!(
            (1..=3).contains(&counts.keep_alives),
            "1 to 3 keep-alives: {case}"
        );
        assert_eq!(counts.keep_alive_deep, 0, "{case}");
        assert_eq!(back_above_0(&sim, low), None, "never above 0: {case}");
        assert_eq!(sim.pacer.base, Some(0), "{case}");
        assert_eq!(sim.pacer.lowered_from, None, "confirmed: {case}");
    }

    /// F-1078 round 3 (T14b, the Opus round-2 review's finding 1). T14 on
    /// paths whose need is near the keep-alive's lead, under its 2.78 ms:
    /// 2.6 and 2.7 ms with 1 ms of work, and 2.7 ms with 3 ms (a tolerance
    /// of 1.5 ms). The lowering holds and is confirmed, and each keep-alive is
    /// led at the direct lead less at most the wake's lateness: none is a
    /// frame woken at its own start. In the Sim each takes one keep-alive,
    /// with E low (from -1.0 ms at the move), so none comes in the band
    /// round 2's guard refused; T14c's creep reaches it, and T18 pins the
    /// guard.
    #[test]
    fn a_present_deadlines_keep_alive_is_led_at_the_direct_lead() {
        let cases: [(&str, Need, u64); 3] = [
            ("2.6", need_2600, WORK),
            ("2.7", need_2700, WORK),
            ("2.7", need_2700, 3 * MS),
        ];
        for (name, need, work) in cases {
            let mut sim = direct_entered(0, FULL, need, -1_000 * US as i64);
            let mut e = Vec::new();
            let (low, t_low) = run_to_low(&mut sim, &mut e);
            let confirms = sim.pacer.counts().lowest_confirms;
            sim.present = Some(1);
            sim.wake_late = 50 * US;
            sim.work = work;
            let first = sim.starts[0].target_ns;
            let mut leads = Vec::new();
            while sim
                .starts
                .last()
                .is_none_or(|start| start.target_ns < first + 15_000 * MS)
            {
                let before = sim.pacer.counts().keep_alives;
                sim.run(1);
                e.push(sim.pacer.reserve().reserve_ns());
                if sim.pacer.counts().keep_alives > before {
                    let start = sim.starts.last().expect("a start");
                    leads.push(i64::try_from(start.target_ns - start.call_ns).unwrap_or(i64::MAX));
                }
            }
            let counts = sim.pacer.counts();
            let direct = sim
                .pacer
                .direct_lead_ns()
                .expect("a G-hat")
                .min(sim.pacer.reserve.ceiling_ns().expect("a ceiling"));
            let e_low = e[low].expect("E at the lowering");
            let bound = keep_alive_bound(&sim, e_low);
            let late = i64::try_from(sim.wake_late).unwrap_or(i64::MAX);
            let case = format!(
                "need {name} ms, work {work}, t_low {t_low}, keep-alive leads {leads:?} \
                 against {direct}, present waits {}: {counts:?}",
                sim.present_waits
            );
            assert!(sim.present_waits > 0, "{case}");
            assert!(
                (1..=bound).contains(&counts.keep_alives),
                "1 to {bound}: {case}"
            );
            assert!(leads.iter().all(|&lead| lead >= direct - late), "{case}");
            assert_eq!(counts.keep_alive_deep, 0, "{case}");
            assert_eq!(back_above_0(&sim, low), None, "never above 0: {case}");
            assert_eq!(counts.lowest_confirms, confirms + 1, "confirmed: {case}");
            println!(
                "need {name} ms, work {work}: keep-alives {} (bound {bound}), leads {leads:?} \
                 against {direct}",
                counts.keep_alives
            );
        }
    }

    /// F-1078 round 3 (T14c, the Fable round-2 review's findings 1 and 2).
    /// T12's creep ([`creep_12_in_120`]) on a present deadline with 3 ms of
    /// work, a tolerance of 1.5 ms, on paths whose need is 2.0, 2.3 and
    /// 2.6 ms: E climbs to the need, through the band from a third of the
    /// refresh less the tolerance (1.28 ms in the Sim) up, where round 2's
    /// guard (the frame's own lead more than the tolerance under the
    /// keep-alive's) led no keep-alive. On a present deadline the Sim's E
    /// climbs six steps at a time (-0.65, -0.05, 0.55, 1.15 ms from T7's
    /// lowering; try 4 of round 3, on T12's 1.7 ms need, crossed the band
    /// in one climb, 1.15 to 1.75 ms, with no keep-alive in it), so these
    /// needs leave E under them inside the band. On each: floor 0 holds to
    /// the confirmation, a keep-alive is led with E in the band, the count
    /// is within the bound ([`keep_alive_bound`]), and each keep-alive is
    /// led at the direct lead less at most the wake's lateness. Printed:
    /// each keep-alive's E (taken at its start) and call lead.
    #[test]
    fn a_present_deadlines_keep_alives_last_to_the_top_of_es_climb() {
        let work = 3 * MS;
        let cases: [(&str, Need); 3] = [("2.0", need_2000), ("2.3", need_2300), ("2.6", need_2600)];
        for (name, need) in cases {
            let mut sim = direct_entered(0, FULL, need, -1_000 * US as i64);
            let mut e = Vec::new();
            let (low, t_low) = run_to_low(&mut sim, &mut e);
            let confirms = sim.pacer.counts().lowest_confirms;
            sim.call_late_of = Some(creep_12_in_120);
            sim.present = Some(1);
            sim.wake_late = 50 * US;
            sim.work = work;
            let first = sim.starts[0].target_ns;
            let mut kept = Vec::new();
            while sim.starts.last().expect("a frame").target_ns < first + t_low + 30_000 * MS {
                let before = sim.pacer.counts().keep_alives;
                sim.run(1);
                if sim.pacer.counts().keep_alives > before {
                    let start = sim.starts.last().expect("a start");
                    let lead = i64::try_from(start.target_ns - start.call_ns).unwrap_or(i64::MAX);
                    kept.push((sim.pacer.keep_alive_e, lead));
                }
            }
            let counts = sim.pacer.counts();
            let direct = sim
                .pacer
                .direct_lead_ns()
                .expect("a G-hat")
                .min(sim.pacer.reserve.ceiling_ns().expect("a ceiling"));
            let tolerance = i64::try_from((work / 2).max(PACE_MAX_SPIN_NS)).unwrap_or(i64::MAX);
            let band = sim.period as i64 / 3 - tolerance;
            let late = i64::try_from(sim.wake_late).unwrap_or(i64::MAX);
            let in_band = kept
                .iter()
                .filter(|&&(e, _)| e.is_some_and(|e| e >= band))
                .count();
            let bound = keep_alive_bound(&sim, e[low].expect("E at the lowering"));
            let case = format!(
                "need {name} ms: E and call lead at each keep-alive {kept:?} against {direct}, \
                 the band from {band}, present waits {}: {counts:?}",
                sim.present_waits
            );
            println!("{case}");
            assert!(sim.present_waits > 0, "{case}");
            assert!(in_band >= 1, "a keep-alive in the band: {case}");
            assert!(
                counts.keep_alives <= bound,
                "within the bound {bound}: {case}"
            );
            assert!(
                kept.iter().all(|&(_, lead)| lead >= direct - late),
                "{case}"
            );
            assert_eq!(counts.keep_alive_deep, 0, "{case}");
            assert_eq!(back_above_0(&sim, low), None, "never above 0: {case}");
            assert_eq!(counts.lowest_confirms, confirms + 1, "confirmed: {case}");
        }
    }

    /// F-1078 round 2 (T15, both council reviews). A lowering's keep-alive
    /// is armed only while it waits: confirmed (T7), or at a plan, path or
    /// display change, it is disarmed, and no later frame tests for one.
    /// Round 3 (the Fable review's finding 5): refuted (the lowest before it
    /// restored) or settled by the ladder (its floor aged out above it and
    /// the probes changed nothing), too. The floor aging out above 0 does
    /// not end the lowering (T9's and T10's): it waits, armed, until the
    /// ladder settles it, and no keep-alive is led while the floor is above
    /// 0.
    #[test]
    fn a_lowerings_keep_alive_is_disarmed_with_it() {
        type Change = fn(&mut Pacer);
        let changes: [(&str, Change); 5] = [
            ("plan", |pacer| pacer.set_plan(PacePlan::Call)),
            ("restore", Pacer::restore_lowest),
            ("settle", |pacer| {
                pacer.probe_at = None;
                pacer.probe_gap_ns = LADDER_DONE_GAP_NS;
                pacer.at_floor(1, 0, true);
            }),
            ("path", |pacer| pacer.set_path(PacePath::WINDOWED)),
            ("display", |pacer| {
                pacer.follow(DELL);
            }),
        ];
        for (name, change) in changes {
            let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
            let mut e = Vec::new();
            run_to_low(&mut sim, &mut e);
            assert!(sim.pacer.keep_alive_e.is_some(), "{name}: armed");
            assert!(sim.pacer.lowered_from.is_some(), "{name}: lowered");
            change(&mut sim.pacer);
            assert_eq!(sim.pacer.keep_alive_e, None, "{name}");
        }
    }

    /// F-1078 round 2 (T16, the independent Opus review's finding 1). A
    /// keep-alive's reading is counted deep whenever it landed past its
    /// target, whatever the floor its own reading left: one whose reading
    /// aged the window out raised the floor to meet it, and the count,
    /// read against that floor, missed it (round 1's first T10 run: 11
    /// keep-alives, 10 counted deep). It drains only what lies past that
    /// floor. T10's four turns do not land a keep-alive's reading on the
    /// window's edge since the room fix moved the keep-alives, so the rule
    /// is pinned on the reading itself.
    #[test]
    fn a_keep_alive_landing_deep_is_counted_whatever_the_floor_its_reading_left() {
        let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
        let mut e = Vec::new();
        run_to_low(&mut sim, &mut e);
        // (late, the floor its reading left, counted deep, the skip it asks for)
        for (late, floor, deep, skip) in [(0, 0, 0, 0), (1, 1, 1, 0), (1, 0, 1, 1), (2, 1, 1, 1)] {
            let mut pacer = sim.pacer.clone();
            pacer.skip_due = 0;
            pacer.moved = None;
            let before = pacer.counts();
            pacer.keep_alive_read(late, floor);
            let counts = pacer.counts();
            let case = format!("late {late}, floor {floor}");
            assert_eq!(
                counts.keep_alive_deep - before.keep_alive_deep,
                deep,
                "{case}"
            );
            assert_eq!(counts.skips - before.skips, skip.min(1), "{case}");
            assert_eq!(pacer.skip_due, skip, "{case}");
        }
    }

    /// F-1078 round 3 (T17, both round-2 reviews). The judge hands a
    /// keep-alive's reading to [`Pacer::keep_alive_read`] with its lateness
    /// and the floor its own push left (T16 pins the count inside): one whose
    /// reading ages the newest depth-0 reading out, landing a refresh deep as
    /// the floor rises to meet it, is counted deep. T10's turn at the
    /// lowering, the keep-alive disarmed from then (a test's write) and armed
    /// again 1 to 12 refreshes before the window ages out, a step under E:
    /// the keep-alives then led land on the window's edge for some of those
    /// offsets (T10's own come at half the span and do not reach it). An
    /// edge is counted where the keep-alive's own reading raised the floor
    /// from 0, the reading before it having left 0 (round 3b, the Opus
    /// review's finding 5); before the re-arm the lowering still waits, at
    /// floor 0.
    #[test]
    fn a_keep_alive_read_on_the_windows_edge_is_counted_deep() {
        let span = FLOOR_SPAN.as_nanos() as u64;
        let step = PACED_MARGIN_STEP_UP.as_nanos() as i64;
        let mut edges = 0;
        for before in 1..=12 {
            let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
            let mut e = Vec::new();
            let (_, t_low) = run_to_low(&mut sim, &mut e);
            sim.need_of = Some(need_3300);
            sim.pacer.keep_alive_e = None;
            run_to(&mut sim, t_low + 100 * MS, &mut e);
            let first = sim.starts[0].target_ns;
            let newest_0 = (0..sim.readings.len())
                .rev()
                .find(|&id| sim.readings[id].late <= 0)
                .map(|id| sim.glasses[id])
                .expect("a depth-0 reading");
            let armed_at = newest_0 + span - before * sim.period - first;
            run_to(&mut sim, armed_at, &mut e);
            assert_eq!(sim.pacer.base, Some(0), "at 0, {before} refreshes before");
            assert!(
                sim.pacer.lowered_from.is_some(),
                "lowered, {before} refreshes before"
            );
            assert_eq!(
                sim.pacer.window.floor(),
                Some(0),
                "floor 0, {before} refreshes before"
            );
            sim.pacer.keep_alive_e = sim.pacer.reserve().reserve_ns().map(|now| now - step);
            let mut kept = Vec::new();
            while sim
                .starts
                .last()
                .is_none_or(|start| start.target_ns < newest_0 + span + 200 * MS)
            {
                let taken = sim.pacer.counts().keep_alives;
                sim.run(1);
                if sim.pacer.counts().keep_alives > taken {
                    kept.push(sim.starts.len() - 1);
                }
            }
            if let Some(due) = sim.queue.iter().map(|&(due, _, _)| due).max() {
                sim.deliver(due);
            }
            // Each keep-alive's reading, found by its glass (one called
            // last may have none yet; one unjudged is counted nowhere), and
            // the floor the reading before it left.
            let read: Vec<(i64, i64, Option<i64>)> = kept
                .iter()
                .filter_map(|&id| {
                    let glass = sim.frame_glass.get(id).copied().flatten()?;
                    let at = sim.glasses.iter().position(|&shown| shown == glass)?;
                    let left = at.checked_sub(1).map(|prior| sim.readings[prior].floor);
                    Some((sim.readings[at].late, sim.readings[at].floor, left))
                })
                .collect();
            let counts = sim.pacer.counts();
            let case = format!(
                "armed {before} refreshes before the edge, keep-alives read (late, floor) \
                 {read:?}: {counts:?}"
            );
            let deep = read.iter().filter(|&&(late, _, _)| late > 0).count() as u64;
            assert_eq!(counts.keep_alive_deep, deep, "{case}");
            // On the edge: the keep-alive's own reading raised the floor
            // from 0 to its lateness.
            edges += read
                .iter()
                .filter(|&&(late, floor, left)| late > 0 && late == floor && left == Some(0))
                .count();
            println!("{case}");
        }
        assert!(edges >= 1, "no keep-alive read on the edge");
    }

    /// F-1078 round 3 (T18, both round-2 reviews' finding 1). A keep-alive
    /// is led only while the frame's own start is still ahead
    /// ([`Pacer::keep_alive_led`]). On a lowered pacer, a frame with its own
    /// lead 1 ms under the keep-alive's and 3 ms of work (a present
    /// deadline's tolerance, 1.5 ms):
    /// - woken 50 us after its own start, it is none, though its room and
    ///   the tolerance reach the keep-alive's lead, and woken exactly at it,
    ///   none (round 3b, the Fable review's finding 1: the guard is strict);
    /// - solved 2 ms before its own start, it is one, led at the
    ///   keep-alive's lead (round 2's guard refused it: its own lead was not
    ///   more than the tolerance under the keep-alive's);
    /// - solved 0.3 ms before, it is one, led at its room, its own lead and
    ///   0.3 ms, within the tolerance of the keep-alive's lead;
    /// - with no slack (the plain path), at its own start, none, and 0.3 ms
    ///   before it, none too: its start is ahead, but its room, 0.7 ms
    ///   under the keep-alive's lead, would land it as a plain frame does.
    #[test]
    fn a_keep_alive_is_led_only_while_the_frames_own_start_is_ahead() {
        let mut sim = direct_entered(0, FULL, need_1700, -1_000 * US as i64);
        let mut e = Vec::new();
        run_to_low(&mut sim, &mut e);
        let pacer = &sim.pacer;
        let lead = pacer
            .direct_lead_ns()
            .expect("a G-hat")
            .min(pacer.reserve.ceiling_ns().expect("a ceiling"));
        let work = 3 * MS;
        let slack = work / 2;
        let own = lead - 1_000 * US as i64;
        let solved = pacer.plan_at_past(sim.now, work, pacer.idle_edge());
        let frame = pacer.plan_on(
            solved.target_ns + 8 * sim.period,
            work,
            own,
            solved.lead,
            false,
        );
        let start = frame.start_ns;
        let kept_at = |now: u64, slack: u64| {
            pacer
                .keep_alive_led(frame, now, work, slack)
                .map(|kept| i64::try_from(kept.target_ns - kept.call_ns).unwrap_or(i64::MAX))
        };
        assert_eq!(
            kept_at(start + 50 * US, slack),
            None,
            "woken after its own start"
        );
        assert_eq!(
            kept_at(start - 2 * MS, slack),
            Some(lead),
            "solved well before it"
        );
        assert_eq!(
            kept_at(start, slack),
            None,
            "woken exactly at its own start"
        );
        assert_eq!(
            kept_at(start - 300 * US, slack),
            Some(own + 300 * US as i64),
            "solved just before it, led at its room"
        );
        assert_eq!(kept_at(start, 0), None, "plainly, at its own start");
        assert_eq!(
            kept_at(start - 300 * US, 0),
            None,
            "plainly, its own start ahead but no room for the lead"
        );
    }

    /// F-1078 C4 under the fixed-lead call plan (T11, the manager's C4
    /// scope add of 2026-12-17: in lane C's W1 window, m held at 4.5 ms,
    /// no direct run descended after the entry and four of seven held
    /// floor 2 for the run). C4's recheck arms on every plan and leads its
    /// frames at least at their own lead ([`Pacer::led_deep`]), so the
    /// direct model's entry, left a refresh deep, comes down to 0 as under
    /// the GPU-end plan. No keep-alive runs: with m held nothing climbs, so
    /// a lowering holds or its own frames refute it. Every seed's entry
    /// leaves the floor above 0 at 1.5 s, a refresh deep or two (the
    /// window's runs held 1 or 2); the startup's trap at 1 is not the
    /// GPU-end plan's share ([`assert_trapped`]), so it is only counted.
    #[test]
    fn a_full_screen_lowest_is_rechecked_under_a_fixed_lead() {
        let mut trapped = 0;
        for seed in 0..DIRECT_SEEDS {
            let mut sim = direct(seed, FULL);
            sim.pacer.set_plan(PacePlan::Call);
            sim.pacer.set_fixed_lead(Some(4_500 * US as i64));
            let mut e = Vec::new();
            run_to(&mut sim, 15_000 * MS, &mut e);
            let counts = sim.pacer.counts();
            let trap = trapped_by_the_startup(&sim);
            trapped += u64::from(trap);
            let entered = sim.floors[frame_at(&sim, 1_500 * MS)];
            let case = format!("seed {seed}: floor {entered:?} at 1.5 s: {counts:?}");
            assert!(
                entered.is_some_and(|floor| floor > 0),
                "entered above 0: {case}"
            );
            let (low, t_low) = first_low(&sim).unwrap_or_else(|| panic!("never at 0: {case}"));
            println!(
                "seed {seed}: floor {entered:?} at 1.5 s, t_low {:.2} s, full-screen rechecks {}",
                t_low as f64 / 1e9,
                counts.full_screen_rechecks
            );
            assert!(t_low <= 3_000 * MS, "floor 0 by 3 s: {t_low}: {case}");
            assert_eq!(back_above_0(&sim, low), None, "never above 0: {case}");
            // (was: on the seeds the startup trapped at 1 only.)
            assert!(counts.full_screen_rechecks >= 1, "{case}");
            assert_eq!(counts.keep_alives, 0, "{case}");
            let depths = sim.depths(frame_at(&sim, t_low + 3_000 * MS));
            let at_zero =
                depths.iter().filter(|&&depth| depth == 0).count() as f64 / depths.len() as f64;
            assert!(
                at_zero >= 0.95,
                "depth 0 from t_low + 3 s: {at_zero}: {case}"
            );
            assert_eq!(
                (sim.pacer.base, sim.pacer.recheck),
                (Some(0), None),
                "{case}"
            );
        }
        println!("fixed lead: the startup trapped {trapped} of {DIRECT_SEEDS} seeds at 1");
    }

    /// The DELL's sim with a lowest floor the ladder set (2: the path a
    /// refresh deeper than on arrival) whose two rechecks read it unchanged.
    fn a_rechecked_lowest() -> Sim {
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += DELL.period_ns;
        assert!(sim.run_until(2_000, |sim| sim.pacer.counts().rebases == 1));
        assert!(sim.run_until(4_000, |sim| sim.pacer.recheck == Some(Recheck::Done)));
        assert_eq!(sim.pacer.counts().rechecks, 2);
        sim
    }

    /// A display, mode or rate change (`change`), or a new pacer, starts
    /// the grid and every lowest again, the recheck's state with them: a
    /// path back a refresh shallower once the recheck is done stays a
    /// refresh deep until then (no probe finds it), and the startup probes
    /// that follow the change read it. A lowest they set is not the
    /// ladder's: nothing rechecks it.
    fn a_change_starts_the_recheck_again(name: &str, change: fn(&mut Sim)) {
        let mut sim = a_rechecked_lowest();
        sim.deadline -= DELL.period_ns;
        let counts = sim.pacer.counts();
        sim.run(2_000);
        assert_eq!(sim.pacer.base, Some(2), "{name}");
        assert_eq!(sim.pacer.counts().probes, counts.probes, "{name}");
        assert!(sim.last_late(20).iter().all(|&late| late == 2), "{name}");
        change(&mut sim);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck, sim.pacer.recheck_at),
            (None, None, None),
            "{name}"
        );
        let rechecks = sim.pacer.counts().rechecks;
        sim.run(2_000);
        assert_eq!(
            (sim.pacer.floor(), sim.pacer.base),
            (Some(1), Some(1)),
            "{name}"
        );
        assert!(sim.last_late(20).iter().all(|&late| late == 1), "{name}");
        assert_eq!(sim.pacer.recheck, None, "{name}");
        assert_eq!(sim.pacer.counts().rechecks, rechecks, "{name}");
    }

    /// A display change starts the recheck again
    /// ([`a_change_starts_the_recheck_again`]).
    #[test]
    fn a_display_change_starts_the_recheck_again() {
        a_change_starts_the_recheck_again("display", |sim| {
            sim.pacer.follow(PaceDisplay { id: 7, ..DELL });
        });
    }

    /// A rate change on the same display (to 144 Hz and back) starts the
    /// recheck again ([`a_change_starts_the_recheck_again`]).
    #[test]
    fn a_rate_change_starts_the_recheck_again() {
        a_change_starts_the_recheck_again("rate", |sim| {
            sim.pacer.follow(PaceDisplay {
                period_ns: 6_944_444,
                ..DELL
            });
            sim.pacer.follow(DELL);
        });
    }

    /// A mode change on the same display (its refresh kind) starts the
    /// recheck again ([`a_change_starts_the_recheck_again`]).
    #[test]
    fn a_mode_change_starts_the_recheck_again() {
        a_change_starts_the_recheck_again("kind", |sim| {
            sim.pacer.follow(PaceDisplay {
                kind: RefreshKind::Adaptive,
                ..DELL
            });
        });
    }

    /// A new pacer (a new session) starts the recheck again
    /// ([`a_change_starts_the_recheck_again`]).
    #[test]
    fn a_new_pacer_starts_the_recheck_again() {
        a_change_starts_the_recheck_again("new pacer", |sim| {
            sim.pacer = call_pacer();
            sim.pacer.follow(DELL);
        });
    }

    /// A reading lower than a lowest whose recheck is done re-arms it: the
    /// new lowest is rechecked in its turn (a recheck drains one target,
    /// and the level under it can be one more). The path back a refresh
    /// shallower once the recheck is done is read by the readings after the
    /// pause (here a steady one: the Sim's lead never goes under the path's
    /// need), which lower the lowest; the recheck runs
    /// [`RECHECK_FIRST_GAP`] into the burst and reads the path unchanged,
    /// the next twice that later too, and it is done.
    #[test]
    fn a_lower_reading_rearms_a_done_recheck() {
        let mut sim = a_rechecked_lowest();
        sim.deadline -= DELL.period_ns;
        sim.run(200);
        assert_eq!(sim.pacer.base, Some(2));
        sim.after_idle(1_000 * MS);
        sim.run(20);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(1), Some(Recheck::ARMED))
        );
        // The lone frame counted below the old lowest is not below this
        // one (F-781): the count starts again.
        assert_eq!(sim.pacer.lone_below, None);
        let rechecks = sim.pacer.counts().rechecks;
        sim.run((RECHECK_FIRST_GAP_NS + 500 * MS) / DELL.period_ns);
        assert_eq!(sim.pacer.counts().rechecks, rechecks + 1);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (
                Some(1),
                Some(Recheck::Armed {
                    tries: 1,
                    once: true,
                    fast: false
                })
            )
        );
        sim.run((2 * RECHECK_FIRST_GAP_NS + 500 * MS) / DELL.period_ns);
        assert_eq!(sim.pacer.counts().rechecks, rechecks + 2);
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (Some(1), Some(Recheck::Done))
        );
        sim.run(20_000);
        assert_eq!(sim.pacer.counts().rechecks, rechecks + 2);
    }

    /// The DELL's sim at the reading that makes a recheck due, with the
    /// lowest the ladder set (2) and the path still there (`back`: back a
    /// refresh shallower once the ladder set it).
    fn a_recheck_due(back: bool) -> Sim {
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += DELL.period_ns;
        assert!(sim.run_until(2_000, |sim| sim.pacer.counts().rebases == 1));
        if back {
            sim.deadline -= DELL.period_ns;
        }
        sim.stop = Some(|pacer| pacer.probe_due == Some(ProbeKind::Recheck));
        sim.run(2_000);
        assert!(sim.stopped, "a recheck due");
        sim.stop = None;
        sim.stopped = false;
        sim
    }

    /// Run `sim` to the reading that gives the recheck its verdict.
    fn to_the_verdict(sim: &mut Sim) {
        sim.run(1);
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Running {
                tries: 0,
                once: false,
                fast: false
            })
        );
        sim.stop = Some(|pacer| !matches!(pacer.recheck, Some(Recheck::Running { .. })));
        sim.run(20);
        assert!(sim.stopped, "a verdict");
        sim.stop = None;
        sim.stopped = false;
    }

    /// A recheck whose drain lands late (a hold of two refreshes on its
    /// frame: the path unchanged would read at the lowest) is inconclusive:
    /// it is armed again, due twice [`RECHECK_FIRST_GAP`] after the next
    /// steady reading at the lowest (the verdict's own, if it is one); that
    /// one reads the path unchanged, the next (its wait doubled again) too,
    /// and the rechecks stop.
    #[test]
    fn a_recheck_read_late_runs_again() {
        let mut sim = a_recheck_due(false);
        sim.probe_holds.push_back((sim.pacer.counts().probes, 2));
        to_the_verdict(&mut sim);
        assert!(sim.last_late(1)[0] > 2, "{:?}", sim.last_late(1));
        let read = *sim.glasses.last().expect("a reading");
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: false,
                fast: false
            })
        );
        assert!(
            sim.pacer
                .recheck_at
                .is_none_or(|due| due == read + 2 * RECHECK_FIRST_GAP_NS),
            "{:?}",
            sim.pacer.recheck_at
        );
        let first = sim.probed_at.len();
        sim.run(20_000);
        assert_eq!(sim.pacer.counts().rechecks, 3);
        assert_eq!(sim.pacer.recheck, Some(Recheck::Done));
        assert_eq!(sim.pacer.base, Some(2));
        assert_eq!(sim.probed_at.len(), first + 2);
        let again = sim.probed_at[first] - read;
        assert!(
            (2 * RECHECK_FIRST_GAP_NS..2 * RECHECK_FIRST_GAP_NS + 500 * MS).contains(&again),
            "{again} ns"
        );
        let last = sim.probed_at[first + 1] - sim.probed_at[first];
        assert!(
            (4 * RECHECK_FIRST_GAP_NS..4 * RECHECK_FIRST_GAP_NS + 500 * MS).contains(&last),
            "{last} ns"
        );
    }

    /// Run `sim` to the next recheck's verdict, its frame held `hold`
    /// refreshes (0: none); the reading that gives it.
    fn to_the_next_verdict(sim: &mut Sim, hold: u64) -> u64 {
        to_the_recheck(sim);
        if hold > 0 {
            sim.probe_holds.push_back((sim.pacer.counts().probes, hold));
        }
        sim.run(1);
        assert!(matches!(sim.pacer.recheck, Some(Recheck::Running { .. })));
        sim.stop = Some(|pacer| !matches!(pacer.recheck, Some(Recheck::Running { .. })));
        sim.run(20);
        assert!(sim.stopped, "a verdict");
        sim.stop = None;
        sim.stopped = false;
        *sim.glasses.last().expect("a reading")
    }

    /// Two rechecks that read the path unchanged with no re-arm between end
    /// the rechecks (lane P's amendment of the owner's ruling, 2026-12-09,
    /// after the council's R1, kept at the 2026-12-10 ruling: one unchanged
    /// reading can be a hold of one refresh on the recheck's frame,
    /// [`a_one_refresh_hold_on_a_rechecks_frame_reads_it_unchanged`]).
    /// The first read unchanged arms the next, its wait doubled; the second
    /// is the last: no probe in two minutes of frames after it. An
    /// inconclusive recheck between them (its frame held two refreshes,
    /// read late) is no verdict: it keeps the first unchanged reading, and
    /// the next read unchanged ends them.
    #[test]
    fn two_unchanged_rechecks_end_them() {
        let mut sim = a_recheck_due(false);
        to_the_verdict(&mut sim);
        let read = *sim.glasses.last().expect("a reading");
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: true,
                fast: false
            })
        );
        let first = sim.probed_at.len();
        let second = to_the_next_verdict(&mut sim, 0);
        assert_eq!(
            (sim.pacer.recheck, sim.pacer.base),
            (Some(Recheck::Done), Some(2))
        );
        let gap = sim.probed_at[first] - read;
        assert!(
            (2 * RECHECK_FIRST_GAP_NS..2 * RECHECK_FIRST_GAP_NS + 500 * MS).contains(&gap),
            "{gap} ns"
        );
        let counts = sim.pacer.counts();
        assert_eq!(counts.rechecks, 2, "{counts:?}");
        while sim.now < second + 120_000 * MS {
            sim.run(1);
        }
        let after = sim.pacer.counts();
        assert_eq!((after.probes, after.rechecks), (counts.probes, 2));
        assert_eq!(sim.pacer.recheck, Some(Recheck::Done));

        let mut sim = a_recheck_due(false);
        to_the_verdict(&mut sim);
        to_the_next_verdict(&mut sim, 2);
        assert!(sim.last_late(1)[0] > 2, "{:?}", sim.last_late(1));
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 2,
                once: true,
                fast: false
            })
        );
        to_the_next_verdict(&mut sim, 0);
        assert_eq!(
            (sim.pacer.recheck, sim.pacer.counts().rechecks),
            (Some(Recheck::Done), 3)
        );
    }

    /// A recheck whose drain lands below the lowest (the path back a
    /// refresh shallower) and whose next frame meets a compositor miss
    /// (reads at the lowest: the guard drops the run) is inconclusive: a
    /// miss in the run reads as a lone early landing does. Armed again (its
    /// wait doubled), the next recheck finds the path (and the lower lowest
    /// is rechecked in its turn); read unchanged, it would be one of the
    /// two that end the rechecks, the path a refresh deep (a miss's skip
    /// drains only its own refresh).
    #[test]
    fn a_recheck_whose_run_is_dropped_runs_again() {
        let mut sim = a_recheck_due(true);
        sim.run(1);
        let drain = sim.frame_glass.last().copied().flatten().expect("a glass");
        sim.missed = vec![drain + DELL.period_ns];
        let held = sim.pacer.counts().shallow_held;
        sim.stop = Some(|pacer| !matches!(pacer.recheck, Some(Recheck::Running { .. })));
        sim.run(20);
        assert!(sim.stopped, "a verdict");
        sim.stop = None;
        sim.stopped = false;
        let counts = sim.pacer.counts();
        assert_eq!(counts.shallow_held, held + 1, "{counts:?}");
        let read = *sim.glasses.last().expect("a reading");
        assert_eq!(
            (sim.pacer.recheck, sim.pacer.base),
            (
                Some(Recheck::Armed {
                    tries: 1,
                    once: false,
                    fast: false
                }),
                Some(2)
            )
        );
        assert!(
            sim.pacer
                .recheck_at
                .is_none_or(|due| due == read + 2 * RECHECK_FIRST_GAP_NS),
            "{:?}",
            sim.pacer.recheck_at
        );
        assert!(sim.run_until(2_000, |sim| sim.pacer.base == Some(1)));
        assert_eq!(sim.pacer.counts().rechecks, 2);
        sim.run(100);
        assert_eq!(sim.pacer.floor(), Some(1));
        assert!(sim.last_late(20).iter().all(|&late| late == 1));
    }

    /// F-780's scenario on the DELL's GPU-end path, two deep, each frame's
    /// work `work`: the path made three deep at 1 s until the ladder takes
    /// 3 as its lowest (its recheck armed); with `back`, two deep again a
    /// second later (the lowest now a refresh too deep), and returned as it
    /// comes back. The DELL's misses are left out: their proven misses step
    /// E back up, and the case is E stepped under the need.
    fn a_lowest_at_3(work: u64, back: bool) -> Sim {
        let t = DELL.period_ns;
        let mut sim = dell_path();
        sim.work = work;
        while sim.now < BASE + 1_000 * MS {
            sim.run(1);
        }
        sim.depth = 3;
        sim.deadline += t;
        assert!(sim.run_until(20_000, |sim| {
            sim.pacer.base == Some(3) && sim.pacer.recheck == Some(Recheck::ARMED)
        }));
        if back {
            let rebased = sim.now;
            while sim.now < rebased + 1_000 * MS {
                sim.run(1);
            }
            sim.depth = 2;
            sim.deadline -= t;
        }
        sim
    }

    /// Run `sim` to the reading that makes a recheck due.
    fn to_the_recheck(sim: &mut Sim) {
        sim.stop = Some(|pacer| pacer.probe_due == Some(ProbeKind::Recheck));
        sim.run(20_000);
        assert!(sim.stopped, "a recheck due");
        sim.stop = None;
        sim.stopped = false;
    }

    /// F-780 (Fable r2-1 on F-691 (b)), option (d): at a false lowest of 3
    /// with the path back at 2 ([`a_lowest_at_3`]), every frame lands
    /// with a refresh of slack and the reserve steps E under the path's
    /// need: at the recheck it is under it, and a recheck called there
    /// would land at the old depth and read no change. Led deep, the
    /// recheck's frame and the two after it land two deep: the guard holds
    /// the first and lowers the floor on the third, and drops nothing. One
    /// recheck finds the path.
    #[test]
    fn a_recheck_led_deep_finds_the_path_under_a_descended_lead() {
        let mut sim = a_lowest_at_3(WORK, true);
        to_the_recheck(&mut sim);
        let margin = sim.pacer.lead_of(false).1.margin_ns.expect("a margin");
        assert!(margin < 250 * US as i64, "E {margin} ns: under the need");
        let counts = sim.pacer.counts();
        assert_eq!(counts.rechecks, 1, "{counts:?}");
        assert!(
            sim.run_until(100, |sim| sim.pacer.base == Some(2)),
            "found by its recheck"
        );
        let after = sim.pacer.counts();
        assert_eq!(after.rechecks, 1, "{after:?}");
        assert_eq!(
            (
                after.shallow_held - counts.shallow_held,
                after.shallow_dropped - counts.shallow_dropped
            ),
            (1, 0),
            "{after:?}"
        );
    }

    /// F-780 (d), the recovery after a recheck finds the path (Fable R1-4a,
    /// M2 of the R1 read-verify): at the false lowest of [`a_lowest_at_3`]
    /// the reserve stepped E under the path's need, so once the floor is
    /// back at 2 the frames called at E land a refresh late. The floor went
    /// below the lowest trusted before it (3), so the reserve keeps judging
    /// against the lead it read there
    /// ([`ReserveController::floor_lowered`], F-805): the first three
    /// such landings read as the display's and join a floor-rise run, whose
    /// check, called at the ceiling, lands at the floor (kept), and the next
    /// late landing is a proven miss. E steps up, the reserve forgets that
    /// lead, and the landings after are E's own misses: they step E up and
    /// join no run. So in the 60 s after the find the floor never rises,
    /// nothing re-bases, and the lowest the recheck lowered is rechecked as
    /// any armed afresh: 4 s later and 8 s after that, both unchanged, then
    /// done, two rechecks. The cost is E's misses until it is back over
    /// the need, each a skip (the miss and the three frames queued behind
    /// it read late): seven, all in the first 0.2 s, then two more when the
    /// reserve's descent steps E once under the need (to 200 µs, the need
    /// 250 µs) to find it. A proven miss is remembered, so that descent is
    /// the slow one, 1,200 clean frames on (7.5 s after the find). Before
    /// F-805 the misses at the find were all the reserve's own and
    /// young (its window thin after the move), the descent the fast one
    /// (120 frames, 0.87 s), and the find cost six. The bound is nine, all
    /// in the first 2 s but the descent's two, and E ends within a step
    /// ([`PACED_MARGIN_STEP_UP`]) of the need. With the reserve's misses
    /// read as the display's and a rise taken without its check, it cycles
    /// (rise, ladder, re-base, recheck, find) every 5 s.
    #[test]
    fn a_path_found_by_its_recheck_recovers_without_a_cycle() {
        const NEED: i64 = 250 * US as i64;
        let mut sim = a_lowest_at_3(WORK, true);
        to_the_recheck(&mut sim);
        assert!(sim.run_until(100, |sim| sim.pacer.base == Some(2)));
        let (found, counts, readings) = (sim.now, sim.pacer.counts(), sim.readings.len());
        assert_eq!(sim.pacer.recheck, Some(Recheck::ARMED), "armed afresh");
        while sim.now < found + 60_000 * MS {
            sim.run(1);
        }
        let after = sim.pacer.counts();
        assert_eq!(
            (
                after.floor_rises - counts.floor_rises,
                after.rebases - counts.rebases,
                after.rechecks - counts.rechecks,
            ),
            (0, 0, 2),
            "{after:?}"
        );
        assert_eq!(
            (sim.pacer.floor(), sim.pacer.base, sim.pacer.recheck),
            (Some(2), Some(2), Some(Recheck::Done))
        );
        assert!(after.skips - counts.skips <= 9, "{after:?}");
        let late: Vec<u64> = sim.readings[readings..]
            .iter()
            .zip(&sim.glasses[readings..])
            .filter(|(reading, _)| reading.late > reading.floor)
            .map(|(_, &glass)| glass - found)
            .collect();
        // After the first 2 s, only the descent's two skips: each miss and
        // the three frames queued behind it, within 100 ms in all.
        let descent: Vec<u64> = late
            .iter()
            .copied()
            .filter(|&at| at >= 2_000 * MS)
            .collect();
        assert!(
            descent.len() <= 8
                && descent
                    .first()
                    .zip(descent.last())
                    .is_none_or(|(first, last)| last - first <= 100 * MS),
            "{late:?}"
        );
        let margin = sim.pacer.lead_of(false).1.margin_ns.expect("a margin");
        let step = PACED_MARGIN_STEP_UP.as_nanos() as i64;
        assert!((NEED..=NEED + step).contains(&margin), "E {margin} ns");
    }

    /// F-780 (d): a hold of two refreshes on the recheck's frame, at the
    /// false lowest of [`a_lowest_at_3`], lands it late (a refresh past the
    /// lowest) and hides its drain: the recheck is inconclusive and armed
    /// again, and the second finds the path. A hold of one refresh lands it
    /// at the lowest instead
    /// ([`a_one_refresh_hold_on_a_rechecks_frame_reads_it_unchanged`]).
    #[test]
    fn a_recheck_a_hold_hides_runs_again_and_finds_the_path() {
        let mut sim = a_lowest_at_3(WORK, true);
        to_the_recheck(&mut sim);
        sim.probe_holds.push_back((sim.pacer.counts().probes, 2));
        to_the_verdict(&mut sim);
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: false,
                fast: false
            }),
            "inconclusive"
        );
        assert_eq!(sim.pacer.base, Some(3));
        assert!(
            sim.run_until(2_000, |sim| sim.pacer.base == Some(2)),
            "found by the second recheck"
        );
        assert_eq!(sim.pacer.counts().rechecks, 2);
    }

    /// F-780 (d), the cost of "rechecked once" (Fable R1-1, Opus R1-1 b): a
    /// hold of one refresh on the recheck's frame (the DELL's ordinary
    /// miss), at the false lowest of [`a_lowest_at_3`] with the path back
    /// at 2, lands it at the lowest, and the two frames behind it queue at
    /// that depth: the recheck reads the path unchanged. Done on that one
    /// reading, every frame would stay a refresh deep while frames run (no
    /// probe at the lowest, and the lead the reserve stepped under the
    /// path's need lands every frame at the old depth). So one unchanged
    /// reading is not the end: the next recheck, twice the wait later,
    /// finds the path (the lower lowest is then rechecked in its turn, and
    /// read unchanged twice, is done).
    #[test]
    fn a_one_refresh_hold_on_a_rechecks_frame_reads_it_unchanged() {
        let mut sim = a_lowest_at_3(WORK, true);
        to_the_recheck(&mut sim);
        sim.probe_holds.push_back((sim.pacer.counts().probes, 1));
        to_the_verdict(&mut sim);
        assert_eq!(sim.last_late(1), [3], "at the lowest");
        let read = *sim.glasses.last().expect("a reading");
        assert_eq!(
            (sim.pacer.recheck, sim.pacer.base),
            (
                Some(Recheck::Armed {
                    tries: 1,
                    once: true,
                    fast: false
                }),
                Some(3)
            )
        );
        let probes = sim.probed_at.len();
        assert!(sim.run_until(20_000, |sim| sim.pacer.base == Some(2)));
        assert_eq!(sim.pacer.counts().rechecks, 2);
        let again = sim.probed_at[probes] - read;
        assert!(
            (2 * RECHECK_FIRST_GAP_NS..2 * RECHECK_FIRST_GAP_NS + 500 * MS).contains(&again),
            "{again} ns"
        );
        sim.run(20_000);
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        assert!(sim.last_late(20).iter().all(|&late| late == 2));
        assert_eq!(
            (sim.pacer.counts().rechecks, sim.pacer.recheck),
            (4, Some(Recheck::Done))
        );
    }

    /// An inconclusive recheck doubles the wait for the next, up to
    /// [`RECHECK_MAX_GAP`] (Fable R1-2, Opus R1-2). At the lowest of
    /// [`a_lowest_at_3`] (the path still three deep), the first frame after
    /// an empty target lands a refresh early every time and the one after
    /// it never (`shallow` 1000, 0): the guard holds every recheck's drain
    /// and drops its run, so every recheck is inconclusive. The first comes
    /// 4 s after the lowest was set, the next ones 8, 16, 32, 64 and 64 s
    /// apart, not every 4 s. A re-arm starts the wait again: the path back
    /// at 2, a steady reading lowers the lowest, and its recheck comes 4 s
    /// later, the next 8 s after that.
    #[test]
    fn an_inconclusive_recheck_doubles_the_wait_for_the_next() {
        const S: u64 = 1_000 * MS;
        let mut sim = a_lowest_at_3(WORK, false);
        sim.shallow = Some((1_000, 0));
        let set = *sim.glasses.last().expect("a reading");
        let (counts, from) = (sim.pacer.counts(), sim.probed_at.len());
        // To the sixth recheck's verdict: 188 s of frames, or 252 s if the
        // last wait were 128 s (the budget, 60 000 frames, is 363 s).
        assert!(sim.run_until(60_000, |sim| {
            sim.pacer.counts().shallow_dropped >= counts.shallow_dropped + 6
        }));
        let after = sim.pacer.counts();
        assert_eq!(
            (
                after.rechecks - counts.rechecks,
                after.probes - counts.probes,
                after.shallow_held - counts.shallow_held,
                after.shallow_dropped - counts.shallow_dropped
            ),
            (6, 6, 6, 6),
            "{after:?}"
        );
        let gaps: Vec<u64> = std::iter::once(&set)
            .chain(&sim.probed_at[from..])
            .collect::<Vec<_>>()
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .collect();
        assert_eq!(gaps.len(), 6, "{gaps:?}");
        for (gap, want) in gaps.iter().zip([4, 8, 16, 32, 64, 64]) {
            assert!((want * S..want * S + S / 2).contains(gap), "{gaps:?}");
        }
        assert_eq!(
            (sim.pacer.base, sim.pacer.recheck),
            (
                Some(3),
                Some(Recheck::Armed {
                    tries: RECHECK_DOUBLINGS,
                    once: false,
                    fast: false
                })
            )
        );
        // A re-arm (a lower reading) starts the wait from the first again.
        sim.depth = 2;
        sim.deadline -= DELL.period_ns;
        assert!(sim.run_until(20_000, |sim| sim.pacer.base == Some(2)));
        assert_eq!(sim.pacer.recheck, Some(Recheck::ARMED));
        let (rearmed, from) = (*sim.glasses.last().expect("a reading"), sim.probed_at.len());
        assert!(sim.run_until(20_000, |sim| sim.probed_at.len() >= from + 2));
        let gaps = [
            sim.probed_at[from] - rearmed,
            sim.probed_at[from + 1] - sim.probed_at[from],
        ];
        for (gap, want) in gaps.iter().zip([4, 8]) {
            assert!((want * S..want * S + S / 2).contains(gap), "{gaps:?}");
        }
    }

    /// [`a_lowest_at_3`] with the path still three deep, at the reading
    /// that makes its recheck due.
    fn a_deep_recheck_due(work: u64) -> Sim {
        let mut sim = a_lowest_at_3(work, false);
        to_the_recheck(&mut sim);
        sim
    }

    /// The lead of `sim`'s newest frame, its reading still to come.
    fn newest_lead(sim: &Sim) -> Lead {
        sim.pacer
            .unread
            .iter()
            .flatten()
            .find(|frame| frame.id == sim.frames - 1)
            .expect("the newest frame unread")
            .lead
    }

    /// Decide by hand from `now` until a frame starts (`now` is then its
    /// start). More than [`DECIDE_BUDGET`] decides fails the test.
    fn start_at_or_after(pacer: &mut Pacer, now: &mut u64) -> PaceStart {
        for _ in 0..DECIDE_BUDGET {
            match pacer.decide(*now, WORK) {
                PaceDecision::Start(start) => return start,
                PaceDecision::WaitUntil(at) => *now = at,
                other => panic!("{other:?}"),
            }
        }
        panic!("no frame started in {DECIDE_BUDGET} decides, at {now}");
    }

    /// F-780 (d): a recheck's frame and the two after it are led deep (at
    /// the ceiling, with room for it) and held, and the reserve reads none
    /// of them: its entry is the same after their readings as before (the
    /// frames queued in front of them are not read either). A rise check
    /// planned while they are read survives them.
    #[test]
    fn the_reserve_reads_none_of_a_rechecks_frames() {
        let mut sim = a_deep_recheck_due(WORK);
        let from = sim.starts.len();
        sim.run(3);
        assert_eq!(sim.pacer.recheck_frames, 0);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        for start in &sim.starts[from..] {
            assert!(start.lead_held, "{start:?}");
            assert_eq!(start.reserve_ns, ceiling, "{start:?}");
        }
        let due = |id: usize| {
            sim.queue
                .iter()
                .find(|&&(_, frame, _)| frame == id as u64)
                .map(|&(due, ..)| due)
        };
        assert!(due(from).is_some(), "the first one's reading to come");
        let last = due(from + 2).expect("the third one's reading to come");
        let entry = dell_entry(&sim);
        sim.pacer.check = Some(RiseCheck {
            level: 4,
            step_from_ns: None,
            floor: 3,
            planned: true,
            left: false,
        });
        sim.deliver(last);
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: true,
                fast: false
            })
        );
        assert_eq!(dell_entry(&sim), entry, "the reserve read none of them");
        assert!(
            sim.pacer
                .check
                .is_some_and(|check| check.planned && check.level == 4),
            "the rise check survives"
        );
    }

    /// F-780 (d), Opus R1-4: a recheck's frame is judged as a rise check's
    /// frame is ([`Pacer::check_landing`]), and the reserve still reads
    /// none of it. Its call back past the slack (a cost miss) or its G-time
    /// spiking past the prediction (a GPU miss, the DELL path's plan being
    /// the GPU-end one) lands it a refresh late, and the landing is ours:
    /// it joins no floor-rise run, so even with two readings at its level
    /// in the run before it, it raises no floor and starts no rise check
    /// (read as the display's, it would raise the floor at once: a frame
    /// called at the ceiling needs no check). The recheck is inconclusive,
    /// and the reserve's entry is the same after the reading as before.
    #[test]
    fn a_miss_of_ours_on_a_rechecks_frame_starts_no_rise() {
        for (name, want) in [("cost", Landing::CostMiss), ("GPU", Landing::GpuMiss)] {
            let mut sim = a_deep_recheck_due(WORK);
            let t = DELL.period_ns;
            let id = sim.starts.len();
            let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
            let gpu = sim.gpu_time(id).expect("a G-time");
            match want {
                Landing::CostMiss => sim.call_late = ceiling.unsigned_abs() + t / 4,
                _ => sim.gpu = vec![(0, gpu), (id, t), (id + 1, gpu)],
            }
            sim.run(1);
            sim.call_late = 0;
            assert!(sim.starts[id].lead_held, "{name}: led deep");
            assert_eq!(sim.starts[id].reserve_ns, ceiling, "{name}");
            let due = sim
                .queue
                .iter()
                .find(|&&(_, frame, _)| frame == id as u64)
                .map(|&(due, ..)| due)
                .expect("its reading to come");
            let entry = dell_entry(&sim);
            let counts = sim.pacer.counts();
            sim.pacer.rise = Some((4, FLOOR_RISE_READINGS - 1));
            sim.deliver(due);
            let reading = *sim.readings.last().expect("its reading");
            let after = sim.pacer.counts();
            assert_eq!(
                (after.floor_rises, after.rise_checks),
                (counts.floor_rises, counts.rise_checks),
                "{name}: {after:?}"
            );
            assert_eq!(
                (sim.pacer.floor(), sim.pacer.rise),
                (Some(3), None),
                "{name}"
            );
            assert!(sim.pacer.check.is_none(), "{name}");
            assert_eq!((reading.late, reading.landing), (4, want), "{name}");
            assert_eq!(
                sim.pacer.recheck,
                Some(Recheck::Armed {
                    tries: 1,
                    once: false,
                    fast: false
                }),
                "{name}"
            );
            assert_eq!(dell_entry(&sim), entry, "{name}: the reserve read none");
        }
    }

    /// F-780 (d), Fable M4: a recheck's frame late by the display's miss
    /// (its call and its GPU end in time, the compositor holding it a
    /// refresh) is the display's, as a rise check's frame's is: it joins a
    /// floor-rise run. With two readings at its level in the run before
    /// it, it is the third, and called at the ceiling it needs no check:
    /// the floor rises at once. The recheck is inconclusive, and the
    /// reserve counts none of it.
    #[test]
    fn a_display_miss_on_a_rechecks_frame_joins_a_rise() {
        let mut sim = a_deep_recheck_due(WORK);
        let id = sim.starts.len();
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        sim.probe_holds.push_back((sim.pacer.counts().probes, 1));
        // The frame, and the next one, whose submit finds its G-time.
        sim.run(2);
        assert!(sim.starts[id].lead_held, "led deep");
        assert_eq!(sim.starts[id].reserve_ns, ceiling);
        let due = sim
            .queue
            .iter()
            .find(|&&(_, frame, _)| frame == id as u64)
            .map(|&(due, ..)| due)
            .expect("its reading to come");
        let entry = dell_entry(&sim);
        let counts = sim.pacer.counts();
        sim.pacer.rise = Some((4, FLOOR_RISE_READINGS - 1));
        sim.deliver(due);
        let reading = *sim.readings.last().expect("its reading");
        assert_eq!(
            (reading.late, reading.landing),
            (4, Landing::CompositorMiss)
        );
        let after = sim.pacer.counts();
        assert_eq!(
            (after.floor_rises, after.rise_checks),
            (counts.floor_rises + 1, counts.rise_checks),
            "{after:?}"
        );
        assert_eq!(sim.pacer.floor(), Some(4));
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: false,
                fast: false
            })
        );
        // The floor moved, so the reserve forgot its phase and leads; it
        // counted nothing of the frame.
        assert_eq!(
            dell_entry(&sim).counts(),
            entry.counts(),
            "the reserve read none"
        );
    }

    /// F-780 (d) on heavy frames (work T/2): a recheck costs one repeat,
    /// its skip's own. The two frames after its skip's are led with the most
    /// lead their decide can still make on their own targets: decided by
    /// hand past the ceiling start's tolerance, the second keeps its target,
    /// called the work after the decide, where the rise check's ceiling
    /// would move it a refresh on (a second repeat).
    #[test]
    fn a_recheck_on_heavy_frames_costs_one_repeat() {
        let t = DELL.period_ns;
        let mut sim = a_deep_recheck_due(t / 2);
        let from = sim.starts.len();
        sim.run(40);
        assert_eq!(sim.pacer.counts().rechecks, 1);
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: true,
                fast: false
            })
        );
        assert_eq!(
            sim.glass_repeats(from - 1),
            1,
            "{:?}",
            sim.target_gaps(from - 1)
        );
        let mut sim = a_deep_recheck_due(WORK);
        sim.run(1);
        assert_eq!(sim.pacer.recheck_frames, 2);
        let target = sim.starts.last().expect("the recheck's frame").target_ns + t;
        let ceiling = sim
            .pacer
            .reserve()
            .ceiling_ns()
            .expect("a ceiling")
            .unsigned_abs();
        let tolerance = (WORK / 2).max(PACE_MAX_SPIN_NS);
        let now = target - ceiling - WORK + tolerance + 1;
        let PaceDecision::Start(start) = sim.pacer.decide(now, WORK) else {
            panic!("the second frame starts")
        };
        assert!(start.target_ns.abs_diff(target) < t / 2, "{start:?}");
        assert_eq!(start.call_ns, now + WORK, "{start:?}");
        assert_eq!(
            start.reserve_ns,
            i64::try_from(start.target_ns - now - WORK).expect("a lead"),
            "{start:?}"
        );
        assert!(start.lead_held);
        assert_eq!(sim.pacer.recheck_frames, 1);
    }

    /// F-780 (d): a recheck dropped while its frames are led deep leaves no
    /// frame deep. Its skip's frame started and the next plan held deep: at
    /// a path change that plan is led again, and every frame after it is
    /// led as any; the next frame after idle (decided by hand, before the
    /// skip's frame's reading came), and the one after it, are led as any.
    #[test]
    fn a_dropped_recheck_leads_no_frame_deep() {
        let full = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        let mut sim = a_deep_recheck_due(WORK);
        sim.run(1);
        assert!(newest_lead(&sim).is_recheck(), "the recheck's frame");
        assert!(matches!(
            sim.pacer.decide(sim.now, WORK),
            PaceDecision::WaitUntil(_)
        ));
        assert!(
            sim.pacer.plan.is_some_and(|plan| plan.lead.is_recheck()),
            "the next one held deep"
        );
        sim.pacer.set_path(full);
        assert_eq!(sim.pacer.recheck_frames, 0);
        assert!(matches!(
            sim.pacer.decide(sim.now, WORK),
            PaceDecision::WaitUntil(_)
        ));
        assert!(
            sim.pacer.plan.is_some_and(|plan| !plan.lead.is_recheck()),
            "led again"
        );
        for _ in 0..3 {
            sim.run(1);
            assert!(!newest_lead(&sim).is_recheck(), "after a path change");
        }
        let mut sim = a_deep_recheck_due(WORK);
        sim.run(1);
        assert!(matches!(
            sim.pacer.decide(sim.now, WORK),
            PaceDecision::WaitUntil(_)
        ));
        let mut now = sim.now + 1_000 * MS;
        let idle = start_at_or_after(&mut sim.pacer, &mut now);
        assert!(
            sim.pacer
                .pending
                .is_some_and(|pending| pending.after_idle && !pending.lead.is_recheck()),
            "after idle"
        );
        assert_eq!(sim.pacer.recheck_frames, 0);
        sim.pacer
            .on_present_called(1 << 20, idle.call_ns, idle.call_ns + 20 * US);
        now = idle.call_ns + 20 * US;
        let _ = start_at_or_after(&mut sim.pacer, &mut now);
        assert!(
            sim.pacer
                .pending
                .is_some_and(|pending| !pending.after_idle && !pending.lead.is_recheck()),
            "the frame after"
        );
    }

    /// F-780 (d): a recheck dropped while its frames are led deep, by a
    /// display change ([`Pacer::follow`]) or by a reading that moves the
    /// floor, leads no more frames deep: its count of frames still to lead
    /// is cleared, and the frames after it are led as any (Fable R1-4e,
    /// Opus R1-3). The floor's move is planted: the next reading, a frame
    /// queued in front of the recheck's, ages a lower floor out.
    #[test]
    fn a_recheck_dropped_by_a_display_or_floor_change_leads_no_frame_deep() {
        fn display(sim: &mut Sim) {
            sim.pacer.follow(PaceDisplay { id: 7, ..DELL });
        }
        fn floor(sim: &mut Sim) {
            let (due, _, glass) = *sim.queue.front().expect("a reading to come");
            let glass = glass.expect("a glass");
            sim.pacer.window.clear();
            sim.pacer.window.push(glass - FLOOR_SPAN_NS - MS, 2);
            sim.pacer.window.push(glass - 10 * MS, 3);
            let changes = sim.pacer.counts().floor_changes;
            sim.deliver(due);
            assert_eq!(sim.pacer.counts().floor_changes, changes + 1);
            assert_eq!(sim.pacer.floor(), Some(3));
        }
        let changes = [("display", display as fn(&mut Sim)), ("floor", floor)];
        for (name, change) in changes {
            let mut sim = a_deep_recheck_due(WORK);
            sim.run(1);
            assert!(
                newest_lead(&sim).is_recheck(),
                "{name}: the recheck's frame"
            );
            assert_eq!(sim.pacer.recheck_frames, 2, "{name}");
            change(&mut sim);
            assert_eq!(sim.pacer.recheck_frames, 0, "{name}");
            for _ in 0..3 {
                sim.run(1);
                assert!(!newest_lead(&sim).is_recheck(), "{name}: led as any");
            }
        }
    }

    /// F-780 (d) on a late wake (Fable R1-4c, Opus R1-3): one of a
    /// recheck's frames planned again from a wake past its start's
    /// tolerance ([`Pacer::plain_replan`]) is led deep at once, with the
    /// most lead the wake leaves on its own target, and starts then.
    /// Planned again at its plain lead, it would wait for that start and be
    /// led deep only there, with no room left: at its plain lead, under the
    /// path's need.
    #[test]
    fn a_rechecks_frame_woken_late_is_led_deep_from_the_wake() {
        let mut sim = a_deep_recheck_due(WORK);
        sim.run(1);
        assert_eq!(sim.pacer.recheck_frames, 2);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let (m, _) = sim.pacer.lead_of(false);
        let PaceDecision::WaitUntil(at) = sim.pacer.decide(sim.now, WORK) else {
            panic!("a wait for the second frame")
        };
        let held = sim.pacer.plan.expect("a held plan");
        assert!(
            held.lead.is_recheck() && held.reserve_ns == ceiling,
            "{held:?}"
        );
        let replans = sim.pacer.counts().replans;
        let tolerance = (WORK / 2).max(PACE_MAX_SPIN_NS);
        let now = at + tolerance + 200 * US;
        let PaceDecision::Start(start) = sim.pacer.decide(now, WORK) else {
            panic!("the second frame starts at the wake")
        };
        assert_eq!(sim.pacer.counts().replans, replans + 1);
        assert_eq!(start.target_ns, held.target_ns, "its own target");
        assert_eq!(start.call_ns, now + WORK, "{start:?}");
        let room = i64::try_from(start.target_ns - now - WORK).expect("a lead");
        assert!(room > m + 1_000 * US as i64, "room {room} ns, m {m} ns");
        assert_eq!(start.reserve_ns, room, "{start:?}");
        assert!(start.lead_held);
        assert_eq!(sim.pacer.recheck_frames, 1);
    }

    /// F-780 (d) under a present deadline (F-446; Fable R1-4b, Opus R1-3):
    /// a recheck's three frames, each the frame a present deadline wants,
    /// are led deep as a plain frame's are ([`Pacer::present_plan_of`]):
    /// each starts at the ceiling, held, after waits that write nothing and
    /// park on the start the pure solve gives (both checked by
    /// [`Sim::run`]). At the false lowest of [`a_lowest_at_3`], the lead
    /// descended under the path's need, they find the path as
    /// [`a_recheck_led_deep_finds_the_path_under_a_descended_lead`]'s do.
    #[test]
    fn a_rechecks_frames_for_a_present_deadline_are_led_deep() {
        let mut sim = a_lowest_at_3(WORK, true);
        to_the_recheck(&mut sim);
        let margin = sim.pacer.lead_of(false).1.margin_ns.expect("a margin");
        assert!(margin < 250 * US as i64, "E {margin} ns: under the need");
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let (counts, waits) = (sim.pacer.counts(), sim.present_waits);
        for frame in 0..3 {
            let at = sim.now;
            let start = present_frame(&mut sim, at);
            assert!(start.lead_held, "{frame}: {start:?}");
            assert_eq!(start.reserve_ns, ceiling, "{frame}: {start:?}");
        }
        assert!(sim.present_waits >= waits + 3, "{}", sim.present_waits);
        assert_eq!(sim.pacer.recheck_frames, 0);
        assert!(
            sim.run_until(100, |sim| sim.pacer.base == Some(2)),
            "found by its recheck"
        );
        let after = sim.pacer.counts();
        assert_eq!(after.rechecks, counts.rechecks, "{after:?}");
        assert_eq!(
            (
                after.shallow_held - counts.shallow_held,
                after.shallow_dropped - counts.shallow_dropped
            ),
            (1, 0),
            "{after:?}"
        );
    }

    /// F-780 (d) and the rise check's suspect (Fable R1-4d): a recheck's
    /// frame says nothing of the lead under suspicion. Read off (queued
    /// behind a late one, or held by the shallow guard), on time or late,
    /// it is no pause and clears nothing; judged below the ceiling (heavy
    /// work leaves its lead short of it), on time or a refresh late as the
    /// display's, it neither counts the suspicion down nor proves it.
    #[test]
    fn a_rechecks_frame_neither_clears_counts_nor_proves_a_suspicion() {
        let (mut sim, frame) = suspicion();
        let left = sim.pacer.suspect.map(|suspect| suspect.left);
        let proven = sim.pacer.counts().rise_checks_proven;
        let recheck = Unread {
            lead: Lead {
                measure: Some(Measure::Recheck),
                ..frame.lead
            },
            ..frame
        };
        for (excess, landing) in [
            (0, Landing::Off),
            (1, Landing::Off),
            (0, Landing::Clean),
            (1, Landing::CompositorMiss),
        ] {
            judge_by_hand(&mut sim, &recheck, excess, landing);
            assert_eq!(
                sim.pacer.suspect.map(|suspect| suspect.left),
                left,
                "{excess} late, {landing:?}"
            );
        }
        assert_eq!(sim.pacer.counts().rise_checks_proven, proven);
    }

    /// A reading the shallow guard holds runs no probe rule through
    /// `on_reading` too: a recheck due when a probe's drain lands below
    /// the lowest, three readings in a row, does not fire on the held
    /// ones.
    #[test]
    fn a_held_reading_fires_no_recheck_due() {
        let mut sim = dell_path();
        while sim.now < BASE + 2_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
        let counts = sim.pacer.counts();
        sim.pacer.recheck = Some(Recheck::ARMED);
        sim.pacer.recheck_at = Some(sim.now);
        sim.shallow = Some((1_000, 1_000));
        sim.pacer.confirm_at = Some(sim.now);
        while sim.now < BASE + 3_000 * MS {
            sim.run(1);
        }
        assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(1), Some(1)));
        let now = sim.pacer.counts();
        assert_eq!(now.shallow_held - counts.shallow_held, 1, "{now:?}");
        assert_eq!(now.rechecks, counts.rechecks, "{now:?}");
    }

    /// T is learned from presented times, not taken from the display: the
    /// DELL reports a 165 Hz period (6 060 606 ns), and its presented times
    /// run 6 057 708 ns apart (session 7). Every target after the first
    /// reading is one of its refreshes, and every frame lands one after.
    #[test]
    fn the_grid_learns_t_from_presented_times() {
        let reported = PaceDisplay {
            period_ns: 6_060_606,
            ..DELL
        };
        let mut sim = Sim::new(reported, 1, 250 * US as i64, 600 * US);
        sim.period = DELL.period_ns;
        sim.run(1_000);
        assert_eq!(sim.pacer.grid().period_ns(), DELL.period_ns);
        for start in &sim.starts[10..] {
            assert_eq!((start.target_ns - BASE) % DELL.period_ns, 0, "{start:?}");
            assert_eq!(start.period_ns, DELL.period_ns);
        }
        assert!(sim.readings.iter().all(|reading| reading.late == 1));
        assert_eq!(sim.pacer.counts().skips, 0);
    }

    /// A display move resets the grid, the floor and the unread frames,
    /// and follows the new display's key; the old display's key keeps its
    /// m. A rate change on the same display is a reset too; following the
    /// same display again is not.
    #[test]
    fn a_display_move_or_a_rate_change_resets_the_grid_and_the_floor() {
        let mut sim = dell(7 * MS);
        sim.run(300);
        let dell_m = sim.pacer.reserve().reserve_ns();
        assert!(
            dell_m < Some(PACED_RESERVE_START.as_nanos() as i64),
            "it descended"
        );
        assert_eq!(sim.pacer.floor(), Some(1));
        let in_flight = sim.queue.front().copied().expect("a frame unread");
        assert_eq!(sim.pacer.follow(LG), 2);
        let grid = sim.pacer.grid();
        assert_eq!(
            (grid.period_ns(), grid.anchor_ns(), grid.samples()),
            (LG.period_ns, None, 0)
        );
        assert_eq!(sim.pacer.floor(), None);
        assert_eq!(sim.unread(), 0);
        assert_eq!(sim.pacer.on_reading(in_flight.1, in_flight.2), None);
        assert_eq!(sim.pacer.grid().anchor_ns(), None, "it taught nothing");
        assert_eq!(
            sim.pacer.reserve().reserve_ns(),
            Some(PACED_RESERVE_START.as_nanos() as i64)
        );
        assert_eq!(sim.pacer.follow(DELL), 3);
        assert_eq!(sim.pacer.reserve().reserve_ns(), dell_m, "kept");

        // The same display at 144 Hz: a new rate, a reset, two drawables.
        let mut sim = dell(600 * US);
        sim.run(100);
        let dell_144 = PaceDisplay {
            period_ns: 6_944_444,
            ..DELL
        };
        assert_eq!(sim.pacer.follow(dell_144), 2);
        assert_eq!(sim.pacer.grid().samples(), 0);
        assert_eq!(sim.pacer.floor(), None);
        sim.period = dell_144.period_ns;
        sim.deadline = dell_144.period_ns + MS;
        sim.last_glass = None;
        sim.queue.clear();
        sim.run(100);
        let samples = sim.pacer.grid().samples();
        assert_eq!(sim.pacer.grid().period_ns(), dell_144.period_ns);
        assert_eq!(sim.pacer.follow(dell_144), 2);
        assert_eq!(sim.pacer.grid().samples(), samples, "no change, no reset");
        assert_eq!(sim.pacer.floor(), Some(1));
    }

    /// Three drawables on a fixed-rate display of 150 Hz or more, two on
    /// every other; m starts at 1.5 ms on each.
    #[test]
    fn three_drawables_only_on_fast_fixed_displays() {
        use RefreshKind::{Adaptive, Fixed};
        let (fast, other) = (3, 2);
        for (period_ns, kind, expected) in [
            (DELL.period_ns, Fixed, fast),
            (6_666_667, Fixed, fast),
            (6_666_668, Fixed, other),
            (6_944_444, Fixed, other),
            (LG.period_ns, Fixed, other),
            (PANEL.period_ns, Adaptive, other),
            (4_166_667, Fixed, fast),
            (4_166_667, Adaptive, other),
            (0, Fixed, other),
        ] {
            let display = PaceDisplay {
                id: 9,
                period_ns,
                kind,
            };
            assert_eq!(display.drawables(), expected, "{display:?}");
            let mut pacer = call_pacer();
            assert_eq!(pacer.follow(display), expected);
            let start = PACED_RESERVE_START.as_nanos() as i64;
            let ceiling = (period_ns * 3 / 4) as i64;
            assert_eq!(pacer.reserve().reserve_ns(), Some(start.min(ceiling)));
        }
    }

    /// The GPU-end judge's rank comes from the display's kind and rate,
    /// never its id (F-281, the manager's ruling of 2026-11-23): 1 up to
    /// 120 Hz adaptive and 75 Hz fixed (each rounded to the nearest Hz),
    /// 6 above them and on an unknown period.
    #[test]
    fn the_judge_rank_follows_the_kind_and_rate_not_the_id() {
        use RefreshKind::{Adaptive, Fixed};
        let fast = FAST_JUDGE_RANK;
        assert_eq!(fast, 6);
        for (period_ns, kind, expected) in [
            // Measured: the panel, the LG, the DELL.
            (PANEL.period_ns, Adaptive, 1),
            (LG.period_ns, Fixed, 1),
            (DELL.period_ns, Fixed, fast),
            // Slower than measured: 60 Hz, either kind.
            (16_666_667, Fixed, 1),
            (16_666_667, Adaptive, 1),
            // The fixed bound: 75 Hz, just under 75.5 Hz, just over it
            // (75.5000006 Hz, a 76 Hz display), 76 Hz.
            (13_333_333, Fixed, 1),
            (13_245_034, Fixed, 1),
            (13_245_033, Fixed, fast),
            (13_157_895, Fixed, fast),
            // Unmeasured fixed rates: 120, 144 and 240 Hz.
            (8_333_333, Fixed, fast),
            (6_944_444, Fixed, fast),
            (4_166_667, Fixed, fast),
            // The adaptive bound: just under 120.5 Hz, just over it
            // (120.5000027 Hz); 144 and 240 Hz.
            (8_298_756, Adaptive, 1),
            (8_298_755, Adaptive, fast),
            (6_944_444, Adaptive, fast),
            (4_166_667, Adaptive, fast),
            // An unknown period.
            (0, Fixed, fast),
            (0, Adaptive, fast),
        ] {
            for id in [PANEL.id, DELL.id, LG.id, 9] {
                let display = PaceDisplay {
                    id,
                    period_ns,
                    kind,
                };
                assert_eq!(display.judge_rank(), expected, "{display:?}");
            }
        }
    }

    /// The pacer takes the judge rank of the display it follows (F-281): the
    /// panel, the DELL, the LG and the panel again give 1, 6, 1, 1, and a
    /// mode change on one display (its period only) changes it too. An
    /// arm's rank holds on every display, whether it is set before the
    /// first follow or after one. Reads the controller's rank, which
    /// `set_judge_rank` copies to every end-lead key (reserve's
    /// `a_new_judge_rank_starts_the_lead_window_over`).
    #[test]
    fn the_pacer_takes_the_judge_rank_of_the_display_it_follows() {
        let rank_on = |pacer: &mut Pacer, display| {
            pacer.follow(display);
            pacer.reserve().judge_rank()
        };
        let mut pacer = Pacer::new();
        let ranks = [PANEL, DELL, LG, PANEL].map(|display| rank_on(&mut pacer, display));
        assert_eq!(ranks, [1, 6, 1, 1]);
        // The DELL's mode set to 60 Hz and back: the same id.
        let dell_60 = PaceDisplay {
            period_ns: 16_666_667,
            ..DELL
        };
        let ranks = [DELL, dell_60, DELL].map(|display| rank_on(&mut pacer, display));
        assert_eq!(ranks, [6, 1, 6]);
        // On the GPU-end plan (the default), whose keys the rank serves.
        assert_eq!(pacer.plan(), PacePlan::GpuEnd);
        // Moved while on a call plan, then back on the GPU-end plan, then
        // full screen: the rank stays the display's.
        let mut planned = Pacer::new();
        planned.set_plan(PacePlan::Call);
        assert_eq!(rank_on(&mut planned, PANEL), 1);
        assert_eq!(rank_on(&mut planned, DELL), 6);
        planned.set_plan(PacePlan::GpuEnd);
        assert_eq!(planned.reserve().judge_rank(), 6);
        planned.set_path(PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        });
        assert_eq!(planned.reserve().judge_rank(), 6);
        assert_eq!(rank_on(&mut planned, LG), 1);
        for (arm, displays) in [
            (1, [DELL, PANEL, LG, dell_60]),
            (6, [PANEL, LG, dell_60, DELL]),
        ] {
            let mut pacer = Pacer::new();
            pacer.set_judge_rank(arm);
            for display in displays {
                assert_eq!(
                    rank_on(&mut pacer, display),
                    arm,
                    "arm {arm} on {display:?}"
                );
            }
            // Set after a follow, on a display whose own rank differs, then
            // moved: the arm holds from the set on.
            let mut pacer = Pacer::new();
            let first = if arm == 1 { DELL } else { PANEL };
            assert_ne!(rank_on(&mut pacer, first), arm);
            pacer.set_judge_rank(arm);
            assert_eq!(pacer.reserve().judge_rank(), arm);
            for display in displays {
                assert_eq!(
                    rank_on(&mut pacer, display),
                    arm,
                    "arm {arm} set after a follow, on {display:?}"
                );
            }
        }
    }

    /// F-446, replacing F-629's first lead (the core's copy of it): after a
    /// follow, a present deadline parked across it is solved on the pacer's
    /// first plan there. Its start, decided for the deadline, starts the
    /// frame that samples the deadline itself (no grid is known yet, so the
    /// plan aims at its own glass), from a pacer with a history (a last
    /// target, unread frames, G-times predicted) as from a fresh one, on
    /// each of the three plans and with a fixed-lead arm. A deadline the
    /// work cannot reach from now starts what plain demand starts: the first
    /// plan, at once or at its start.
    #[test]
    fn a_present_deadline_after_a_follow_starts_the_frame_that_samples_it() {
        let check = |pacer: &mut Pacer, display: PaceDisplay, now: u64, name: &str| {
            pacer.follow(display);
            let deadline = now + 400 * MS + 1_234;
            let start = pacer
                .present_start(now, WORK, deadline)
                .expect("a display with a period");
            assert!(start > now, "{name} on {display:?}: parked");
            let PaceDecision::Start(frame) = pacer.decide_for(start, WORK, Some(deadline)) else {
                panic!("{name} on {display:?}: the frame starts at its start")
            };
            assert_eq!(
                frame.glass_ns, deadline,
                "{name} on {display:?}: samples it"
            );
            let mut late = pacer.clone();
            late.follow(PaceDisplay { id: 99, ..display });
            let under = late
                .present_start(now, WORK, now + 1)
                .expect("a display with a period");
            match late.clone().decide_for(now, WORK, None) {
                PaceDecision::WaitUntil(first) => assert_eq!(
                    under, first,
                    "{name} on {display:?}: a deadline under the work waits for the first plan"
                ),
                PaceDecision::Start(_) => assert!(
                    under <= now,
                    "{name} on {display:?}: a deadline under the work starts at once"
                ),
                other => panic!("{name} on {display:?}: {other:?}"),
            }
        };
        assert_eq!(
            Pacer::new().present_start(BASE, WORK, BASE + MS),
            None,
            "no display"
        );
        for (name, plan) in [
            ("call", PacePlan::Call),
            ("gpu end", PacePlan::GpuEnd),
            ("one-sided", PacePlan::OneSided),
        ] {
            let mut sim = Sim::gpu_end(DELL, 1, 250 * US as i64, 0, 2 * MS);
            sim.pacer.set_plan(plan);
            sim.run(200);
            assert!(sim.pacer.gpu_prediction().is_some(), "{name}: predicted");
            let now = sim.now + 100 * MS;
            let mut pacer = sim.pacer;
            for (k, display) in [LG, PANEL, DELL].into_iter().enumerate() {
                check(&mut pacer, display, now + k as u64 * 500 * MS, name);
            }
        }
        let mut armed = call_pacer();
        armed.set_fixed_lead(Some(2 * MS as i64));
        check(&mut armed, PANEL, BASE, "the arm");
    }

    /// The panel's path as 2026-11-20's frames read it (F-155): two
    /// drawables, a frame on the glass two refreshes after its target, a
    /// drawable given back 1.1 ms after the latch of the frame after its
    /// own, readings 1 ms after the glass. Run 300 frames, then the
    /// compositor holds the next frame one refresh: returns the sim, the
    /// held frame and the counts before it.
    fn a_miss_on_the_panel() -> (Sim, usize, PaceCounts) {
        let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS).with_drawables(1_100 * US);
        sim.run(300);
        let before = sim.pacer.counts();
        assert_eq!(before.acquire_moves, 0, "every drawable before its call");
        assert_eq!(sim.pacer.floor(), Some(2));
        let held = sim.starts.len();
        sim.holds.push_back((before.skips, 1));
        sim.run(100);
        (sim, held, before)
    }

    /// F-155 (rule 7). A miss keeps both of the panel's drawables a
    /// refresh longer, so the next frame's drawable comes 1.1 ms after its
    /// own target. Moved to the next target and called there, that frame
    /// lands at the floor: the miss is the only frame deeper than the floor,
    /// no call is late, and the miss's reading skips nothing (the move
    /// drained the target it would). Without the move, the frames behind
    /// the miss called late into the next latch one after another until
    /// the miss's reading skipped a target: 3 more frames a refresh deep, as
    /// in the panel's runs.
    #[test]
    fn a_miss_holding_both_drawables_costs_one_deep_frame_not_a_chain() {
        let (sim, held, before) = a_miss_on_the_panel();
        let depths = sim.depths(held);
        assert_eq!(depths[..5], [3, 2, 2, 2, 2], "one deep frame");
        assert!(depths[1..].iter().all(|&depth| depth == 2), "{depths:?}");
        assert_eq!(sim.late_calls(held), Vec::<usize>::new());
        assert_eq!(sim.moved, [held + 1], "the frame after the miss moved");
        // The hold's refresh is the glass's only repeat; the move steps
        // over that one target, and nothing more is skipped.
        assert_eq!(sim.glass_repeats(held - 1), 1);
        let counts = sim.pacer.counts();
        assert_eq!(counts.acquire_moves, 1);
        assert_eq!(
            (counts.skips, counts.skipped_targets, counts.probes),
            (before.skips, before.skipped_targets, before.probes)
        );
        assert_eq!(sim.target_gaps(held - 1)[..3], [1, 2, 1]);
    }

    /// The moved frame misses too (held a refresh as well): the frame after
    /// it moves again and lands at the floor. Two repeats (the holds'),
    /// two deep frames, two moves, and no skip or floor rise.
    #[test]
    fn a_moved_frame_that_misses_too_moves_the_next_and_the_chain_ends() {
        let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS).with_drawables(1_100 * US);
        sim.run(300);
        let before = sim.pacer.counts();
        let held = sim.starts.len();
        sim.holds.extend([(before.skips, 1), (before.skips, 1)]);
        sim.run(100);
        let depths = sim.depths(held);
        assert_eq!(depths[..4], [3, 3, 2, 2], "two deep frames");
        assert!(depths[2..].iter().all(|&depth| depth == 2), "{depths:?}");
        assert_eq!(sim.moved, [held + 1, held + 2]);
        assert_eq!(sim.glass_repeats(held - 1), 2);
        assert_eq!(sim.late_calls(held), Vec::<usize>::new());
        let counts = sim.pacer.counts();
        assert_eq!(
            (
                counts.acquire_moves,
                counts.skips,
                counts.floor_rises,
                counts.acquire_kept
            ),
            (2, before.skips, before.floor_rises, 0)
        );
    }

    /// A stretch where calls at target − m miss: for 60 frames the panel's
    /// path needs 0.3 ms more lead than m. A moved frame misses and moves
    /// the next, so moving every frame would halve the rate; after
    /// [`MOVES_IN_A_ROW`] moves the frames keep their plans, call late and
    /// run a refresh deep at full rate, as before rule 7, until the floor
    /// rise's check (F-303) lands at the floor from the ceiling: m was
    /// short, and steps up past the path's need, so the rest of the stretch
    /// lands at the floor. Once the path is back the frames stay there, a
    /// frame a refresh.
    #[test]
    fn a_stretch_of_misses_moves_two_frames_and_keeps_the_rate() {
        let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS).with_drawables(1_100 * US);
        sim.run(300);
        let before = sim.pacer.counts();
        let m = sim.starts.last().expect("frames").reserve_ns;
        let from = sim.starts.len();
        let path = sim.deadline;
        sim.deadline = add_signed(2 * PANEL.period_ns + 300 * US, m);
        sim.run(60);
        let end = sim.starts.len();
        sim.deadline = path;
        sim.run(120);
        let counts = sim.pacer.counts();
        let rate = sim.frames_per_refresh(from, end);
        assert!(rate > 0.9, "{rate} frames a refresh: {counts:?}");
        // The first frame of the stretch misses; the two after it move.
        assert_eq!(sim.moved[..2], [from + 1, from + 2], "{:?}", sim.moved);
        assert_eq!(
            counts.rise_checks_kept - before.rise_checks_kept,
            1,
            "{counts:?}"
        );
        let stepped = sim.starts.last().expect("frames").reserve_ns;
        assert!(stepped >= m + 300 * US as i64, "m {m} to {stepped}");
        assert!(sim.depths(end - 30)[..30].iter().all(|&depth| depth == 2));
        let last = sim.starts.len() - 60;
        assert!(sim.depths(last).iter().all(|&depth| depth == 2));
        assert!((sim.frames_per_refresh(last, sim.starts.len()) - 1.0).abs() < 1e-9);
        assert_eq!(sim.pacer.floor(), Some(2));
        assert!(counts.acquire_moves - before.acquire_moves <= 2 * u64::from(MOVES_IN_A_ROW));
        assert!(counts.acquire_kept > before.acquire_kept, "{counts:?}");
    }

    /// Two moves before the reading of the miss before them (the DELL, read
    /// 15 ms after the glass): a frame held two refreshes moves the second
    /// frame after it, which is held a refresh too and moves the second
    /// after it. The newer move drained the second hold's queue, not the
    /// miss's, so the miss's reading is credited only that one and still
    /// skips the target its own queue needs: the targets stepped over are
    /// the holds' three refreshes, the glass's only repeats, and the frames
    /// are back at the floor 5 after the miss. Credited both moves, the
    /// reading would leave that target to a later one, the frames a refresh
    /// deep for longer (21 two-move cases on this Sim: no case steps over
    /// more than its holds either way, and the newer move alone drains
    /// sooner in 5 and later in 1).
    #[test]
    fn a_reading_is_credited_only_the_newest_move() {
        let mut sim = dell(15 * MS).with_drawables(1_100 * US);
        sim.run(300);
        let before = sim.pacer.counts();
        let held = sim.starts.len();
        sim.holds.push_back((before.skips, 2));
        sim.run(2);
        sim.holds.push_back((sim.pacer.counts().skips, 1));
        sim.run(100);
        let counts = sim.pacer.counts();
        assert_eq!(sim.moved, [held + 2, held + 4]);
        let stepped = counts.skipped_targets - before.skipped_targets + counts.acquire_moves;
        assert_eq!(stepped, 3, "{counts:?}");
        assert_eq!(sim.glass_repeats(held - 1), 3);
        let depths = sim.depths(held);
        assert_eq!(depths[..6], [3, 3, 3, 3, 2, 1], "{depths:?}");
        assert!(depths[5..].iter().all(|&depth| depth == 1), "{depths:?}");
    }

    /// A skip already due when a drawable comes late is the move. On a path
    /// at floor 0 whose readings come 0.5 ms after the glass, the miss's
    /// reading asks for a skip before the next frame's drawable comes, and
    /// the move takes it; read 2 ms after the glass, the move comes first
    /// and the reading skips nothing. Either way one target is stepped
    /// over, and the frame after the miss lands at the floor.
    #[test]
    fn a_skip_due_when_the_drawable_comes_is_taken_by_the_move() {
        for (lag, skips, moves) in [(500 * US, 1, 0), (2 * MS, 0, 1)] {
            let mut sim = Sim::new(PANEL, 0, 250 * US as i64, lag).with_drawables(1_100 * US);
            sim.run(300);
            let before = sim.pacer.counts();
            let held = sim.starts.len();
            sim.holds.push_back((before.skips, 1));
            sim.run(100);
            let counts = sim.pacer.counts();
            assert_eq!(sim.moved, [held + 1], "lag {lag}");
            assert_eq!(
                (
                    counts.skips - before.skips,
                    counts.skipped_targets - before.skipped_targets,
                    counts.acquire_moves - before.acquire_moves
                ),
                (skips, skips, moves),
                "lag {lag}"
            );
            let depths = sim.depths(held);
            assert_eq!(depths[0], 1, "lag {lag}");
            assert!(
                depths[1..].iter().all(|&depth| depth == 0),
                "lag {lag}: {depths:?}"
            );
            assert_eq!(sim.glass_repeats(held - 1), 1, "lag {lag}");
            assert_eq!(sim.late_calls(held), Vec::<usize>::new(), "lag {lag}");
        }
    }

    /// The DELL's three drawables. Held one refresh, a frame leaves one
    /// drawable free: the frame queued behind it is called on time, nothing
    /// moves, and the miss's reading drains the queue with one skip, as
    /// before rule 7. Held two refreshes, the second frame after it waits
    /// for a drawable and moves one target; the miss's reading then skips
    /// only the one the move left. Either way the targets stepped over are
    /// the hold's refreshes, which are the glass's only repeats.
    #[test]
    fn the_dell_moves_a_frame_only_when_a_hold_takes_its_third_drawable() {
        for (hold, moved, depths) in [(1_u64, vec![], [2, 2, 2, 1]), (2, vec![2], [3, 3, 2, 1])] {
            let mut sim = dell(MS).with_drawables(1_100 * US);
            sim.run(300);
            let before = sim.pacer.counts();
            let held = sim.starts.len();
            sim.holds.push_back((before.skips, hold));
            sim.run(100);
            let counts = sim.pacer.counts();
            let moved: Vec<_> = moved.iter().map(|after| held + after).collect();
            assert_eq!(sim.moved, moved, "hold {hold}");
            assert_eq!(sim.depths(held)[..4], depths, "hold {hold}");
            assert!(sim.depths(held)[4..].iter().all(|&depth| depth == 1));
            assert_eq!(
                counts.skipped_targets - before.skipped_targets + counts.acquire_moves,
                hold,
                "hold {hold}"
            );
            assert_eq!(counts.skips - before.skips, 1, "hold {hold}");
            assert_eq!(sim.glass_repeats(held - 1), hold, "hold {hold}");
            assert_eq!(sim.late_calls(held), Vec::<usize>::new(), "hold {hold}");
        }
    }

    /// A drawable in time, or late by no more than the slack, keeps the
    /// plan; a drawable later than a whole refresh past the call moves the
    /// frame two targets, to the first whose call is still ahead. A frame
    /// already called is not moved.
    #[test]
    fn a_late_drawable_moves_the_frame_to_the_first_call_still_ahead() {
        let t = LG.period_ns;
        for (after_call, targets) in [
            (0, 0),
            (PACED_CALL_SLACK_NS, 0),
            (PACED_CALL_SLACK_NS + 1, 1),
            (t - 1, 1),
            (t, 2),
            (t + MS, 2),
        ] {
            let mut pacer = call_pacer();
            pacer.follow(LG);
            let PaceDecision::Start(start) = pacer.decide(BASE, WORK) else {
                panic!("the first frame starts")
            };
            // Its drawable held: the acquire waits from the build's end.
            let moved = pacer.on_acquired(start.call_ns - WORK / 2, start.call_ns + after_call);
            let expected = (targets > 0).then(|| PaceStart {
                target_ns: start.target_ns + targets * t,
                glass_ns: start.glass_ns + targets * t,
                call_ns: start.call_ns + targets * t,
                ..start
            });
            assert_eq!(moved, expected, "{after_call} ns after the call");
            assert_eq!(pacer.counts().acquire_moves, targets);
            pacer.on_present_called(
                1,
                start.call_ns + after_call + MS,
                start.call_ns + after_call + MS,
            );
            assert_eq!(
                pacer.on_acquired(start.call_ns, start.call_ns + 3 * t),
                None,
                "called"
            );
            // The next frame is planned after the moved one.
            let next = match pacer.decide(start.call_ns + after_call + MS, WORK) {
                PaceDecision::WaitUntil(at) => match pacer.decide(at, WORK) {
                    PaceDecision::Start(next) => next,
                    other => panic!("{other:?}"),
                },
                PaceDecision::Start(next) => next,
                other => panic!("{other:?}"),
            };
            assert_eq!(next.target_ns, start.target_ns + (targets + 1) * t);
        }
        // Two targets' skip due when the drawable comes a target late: the
        // move takes it whole, as `decide` would have, and readings are
        // judged again from the moved frame.
        let mut pacer = call_pacer();
        pacer.follow(LG);
        let PaceDecision::Start(start) = pacer.decide(BASE, WORK) else {
            panic!("the first frame starts")
        };
        pacer.skip_due = 2;
        let moved = pacer
            .on_acquired(
                start.call_ns - WORK / 2,
                start.call_ns + PACED_CALL_SLACK_NS + 1,
            )
            .expect("moved");
        assert_eq!(moved.target_ns, start.target_ns + 2 * t);
        assert_eq!((pacer.skip_due, pacer.counts().acquire_moves), (0, 0));
        assert_eq!(pacer.judge_from, Some(moved.target_ns));
    }

    /// F-691 (b): a probe due when its frame's drawable comes late is spent
    /// by the move, as `decide` spends it: a recheck, its frame not led
    /// deep (F-780 (d)), is inconclusive and armed again, a
    /// ladder probe's gap doubles and marks the floor probed, a
    /// confirmation's time clears. Its skip goes with it, and the other
    /// probes' state stays.
    #[test]
    fn a_move_spends_a_due_probe_as_decide_does() {
        let t = LG.period_ns;
        for kind in ["ladder", "confirm", "recheck"] {
            let mut pacer = call_pacer();
            pacer.follow(LG);
            let PaceDecision::Start(start) = pacer.decide(BASE, WORK) else {
                panic!("the first frame starts")
            };
            pacer.skip_due = 1;
            pacer.probe_gap_ns = PROBE_FIRST_GAP_NS;
            pacer.floor_probed = false;
            pacer.confirm_at = Some(BASE);
            pacer.recheck = Some(Recheck::ARMED);
            match kind {
                "ladder" => pacer.probe_due = Some(ProbeKind::Ladder),
                "confirm" => pacer.probe_due = Some(ProbeKind::Confirm),
                _ => pacer.probe_due = Some(ProbeKind::Recheck),
            }
            let moved = pacer
                .on_acquired(
                    start.call_ns - WORK / 2,
                    start.call_ns + PACED_CALL_SLACK_NS + 1,
                )
                .expect("moved");
            assert_eq!(moved.target_ns, start.target_ns + t, "{kind}");
            assert_eq!(pacer.skip_due, 0, "{kind}");
            assert_eq!(pacer.probe_due, None, "{kind}");
            let ladder = kind == "ladder";
            assert_eq!(
                (pacer.probe_gap_ns, pacer.floor_probed),
                (PROBE_FIRST_GAP_NS << u32::from(ladder), ladder),
                "{kind}"
            );
            assert_eq!(
                pacer.confirm_at,
                (kind != "confirm").then_some(BASE),
                "{kind}"
            );
            // A recheck its frame's acquire spends is not led deep (F-780
            // (d)): inconclusive, armed again, its wait doubled; one not
            // due stands as it stood.
            assert_eq!(
                pacer.recheck,
                Some(Recheck::Armed {
                    tries: u8::from(kind == "recheck"),
                    once: false,
                    fast: false
                }),
                "{kind}"
            );
            assert_eq!(pacer.recheck_frames, 0, "{kind}");
        }
    }

    /// Rule 7 moves a frame only on a held drawable: its acquire after the
    /// planned call plus the slack, and a wait for it above
    /// [`HELD_DRAWABLE_WAIT`]. As late with a shorter wait, the frame's own
    /// build overran: it keeps its plan, counted apart. A held drawable in
    /// time moves nothing.
    #[test]
    fn only_a_held_drawable_moves_a_frame() {
        let t = LG.period_ns;
        let held = HELD_DRAWABLE_WAIT_NS;
        let late = PACED_CALL_SLACK_NS + 1;
        for (after_call, wait, moves, overruns) in [
            (0, MS, 0, 0),
            (PACED_CALL_SLACK_NS, MS, 0, 0),
            (late, 0, 0, 1),
            (late, held, 0, 1),
            (late, held + 1, 1, 0),
            (t, held, 0, 1),
            (t, held + 1, 2, 0),
        ] {
            let mut pacer = call_pacer();
            pacer.follow(LG);
            let PaceDecision::Start(start) = pacer.decide(BASE, WORK) else {
                panic!("the first frame starts")
            };
            let acquired = start.call_ns + after_call;
            let moved = pacer.on_acquired(acquired - wait, acquired);
            let case = format!("{after_call} ns after the call, {wait} ns of wait");
            assert_eq!(moved.is_some(), moves > 0, "{case}");
            let counts = pacer.counts();
            assert_eq!(
                (counts.acquire_moves, counts.acquire_overruns),
                (moves, overruns),
                "{case}"
            );
        }
    }

    /// F-164's overrun on the panel: after cheap frames the work estimate is
    /// short, a build takes 0.8 ms longer, and the acquire returns 0.3 ms
    /// after the planned call with the drawable free. The frame keeps its
    /// plan and is called late; with m's room it still makes its latch, so
    /// nothing repeats. Moved, it would have cost a repeat for certain (on
    /// plan 2's panel 15 repeats from 12 such events, against P4's 1).
    #[test]
    fn a_build_overrun_past_the_call_is_called_late_not_moved() {
        let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS).with_drawables(1_100 * US);
        sim.run(300);
        let before = sim.pacer.counts();
        let late = sim.starts.len();
        sim.overruns.push((late, 800 * US));
        sim.run(100);
        assert_eq!(sim.moved, Vec::<usize>::new(), "not moved");
        let counts = sim.pacer.counts();
        assert_eq!(counts.acquire_overruns - before.acquire_overruns, 1);
        assert_eq!(counts.acquire_moves, before.acquire_moves);
        assert_eq!(sim.late_calls(late), [late], "called late on its plan");
        let depths = sim.depths(late);
        assert!(depths.iter().all(|&depth| depth == 2), "{depths:?}");
        assert_eq!(sim.glass_repeats(late - 1), 0, "it made its latch");
        assert_eq!(sim.target_gaps(late - 1)[..3], [1, 1, 1]);
    }

    /// An overrun right after a miss: the frame behind the miss is late from
    /// its build and its drawable held (it waits past its call). The held
    /// drawable decides: it moves, as any frame behind a miss does.
    #[test]
    fn a_frame_behind_a_miss_moves_even_when_its_build_overran() {
        let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS).with_drawables(1_100 * US);
        sim.run(300);
        let before = sim.pacer.counts();
        let held = sim.starts.len();
        sim.holds.push_back((before.skips, 1));
        sim.overruns.push((held + 1, 800 * US));
        sim.run(100);
        assert_eq!(sim.moved, [held + 1]);
        assert_eq!(sim.depths(held)[..5], [3, 2, 2, 2, 2], "one deep frame");
        assert_eq!(
            sim.pacer.counts().acquire_overruns,
            before.acquire_overruns,
            "a held drawable, not an overrun"
        );
    }

    /// The bound counts moves in a row of held drawables. An overrun ends
    /// the run (its drawable was free when asked for, so the hold is over)
    /// and the count starts again: held, held, overrun, held, held, held
    /// moves, moves, calls late, moves, moves, and keeps the last plan, so
    /// four moves in six frames is the intended outcome.
    #[test]
    fn an_overrun_ends_a_run_of_moves() {
        let mut pacer = call_pacer();
        pacer.follow(LG);
        let late = PACED_CALL_SLACK_NS + 1;
        let mut now = BASE;
        let mut moved = Vec::new();
        for (frame, held) in [true, true, false, true, true, true]
            .into_iter()
            .enumerate()
        {
            let start = by_hand(&mut pacer, now, None);
            let acquired = start.call_ns + late;
            let wait = if held {
                HELD_DRAWABLE_WAIT_NS + 1
            } else {
                HELD_DRAWABLE_WAIT_NS
            };
            let plan = pacer.on_acquired(acquired - wait, acquired);
            moved.push(plan.is_some());
            let called = plan.map_or(acquired, |plan| plan.call_ns);
            pacer.on_present_called(frame as u64 + 1, called, called);
            now = called + MS;
        }
        assert_eq!(moved, [true, true, false, true, true, false]);
        let counts = pacer.counts();
        assert_eq!(
            (
                counts.acquire_moves,
                counts.acquire_overruns,
                counts.acquire_kept
            ),
            (4, 1, 1)
        );
    }

    /// The host's wait spins at most a quarter of a millisecond: the link
    /// thread's spin tail does, and a call later than that is a cost miss.
    #[test]
    fn the_wait_contract_spins_at_most_a_quarter_millisecond() {
        assert!(crate::link_thread::SPIN_TAIL <= PACE_MAX_SPIN);
        assert_eq!(crate::PACED_CALL_SLACK, PACE_MAX_SPIN);
    }

    /// Session 7's V3' runs on the DELL, the LG and the panel (`runs.md`),
    /// one line a run: its name, T, the lead, the reading lag p50 (µs), its
    /// floor and V3''s own floor at its end (`runs.md`'s `floor T` and
    /// `pacer floor (end)`), the targets V3' skipped, then each frame's level
    /// in refreshes, in frame order, as `level*count` (`-`: no reading). A
    /// level is glass − target, except that a frame that reached the glass
    /// one refresh after the frame before it may have ridden V3''s queue,
    /// which the replay's Fifo rebuilds for the pacer's own frames: it is
    /// replayed at the lowest of its own level, the levels that frames
    /// landing after an empty refresh showed within 1 s after it, and the
    /// level of V3''s next skip frame.
    const SESSION_7: &str = include_str!("../tests/fixtures/pace-session7-v3p.txt");

    /// Each run replayed through the pacer: frame i lands its level after
    /// the pacer's own target, in order (Fifo), its reading the run's lag
    /// later. The floor (the median of the floor after each reading, as
    /// `runs.md` takes it) and the floor at the end are the run's: 1 on the
    /// DELL and the LG, 2 on the panel. The refreshes the pacer chose to
    /// repeat (skipped targets and probes) are no more than V3''s skipped
    /// targets and five, past the startup probes, counted apart (V3' took
    /// none): those are at most the drawables and two, a startup queue as
    /// deep as it can be. Printed with `--nocapture`.
    #[test]
    fn session_7_replays_give_each_runs_floor() {
        let mut runs = 0;
        let mut wrong = Vec::new();
        for line in SESSION_7.lines().filter(|line| !line.starts_with('#')) {
            let mut fields = line.split_whitespace();
            let mut next = || fields.next().expect("a field");
            let name = next().to_owned();
            let period_ns: u64 = next().parse().expect("T");
            let _lead_us: u64 = next().parse().expect("the lead");
            let lag_us: u64 = next().parse().expect("the lag");
            let floor: i64 = next().parse().expect("the floor");
            let end_floor: i64 = next().parse().expect("the floor at the end");
            let v3_skipped: u64 = next().parse().expect("V3''s skipped targets");
            let mut script = Vec::new();
            for run in fields {
                let (level, count) = run.split_once('*').expect("level*count");
                let level = (level != "-").then(|| level.parse::<i64>().expect("a level"));
                let count: usize = count.parse().expect("a count");
                script.extend(std::iter::repeat_n(level, count));
            }
            let display = [("dell", DELL), ("lg", LG), ("panel", PANEL)]
                .into_iter()
                .find(|(display, _)| name.contains(display))
                .expect("a known display")
                .1;
            let display = PaceDisplay {
                period_ns,
                ..display
            };
            let mut sim = Sim::new(display, 1, 0, lag_us * US);
            let frames = script.len() as u64;
            sim.script = Some(script);
            sim.run(frames);
            let mut floors: Vec<i64> = sim.readings.iter().map(|reading| reading.floor).collect();
            floors.sort_unstable();
            let median = floors[floors.len() / 2];
            let counts = sim.pacer.counts();
            let chosen = counts.skipped_targets + counts.probes - counts.startup_probes;
            println!(
                "{name}: {frames} frames, floor p50 {median} end {:?}, repeats chosen {chosen} (V3' {v3_skipped}), {counts:?}",
                sim.pacer.floor()
            );
            if (median, sim.pacer.floor()) != (floor, Some(end_floor))
                || chosen > v3_skipped + 5
                || counts.startup_probes > u64::from(display.drawables()) + 2
            {
                wrong.push(name);
            }
            runs += 1;
        }
        assert!(wrong.is_empty(), "{wrong:?}");
        assert_eq!(runs, 20, "seven DELL, seven LG and six panel runs");
    }

    const fn signed_us(us: u64) -> i64 {
        (us * US) as i64
    }

    /// The 2026-12-08 window run's compositor misses on the DELL, from its
    /// two head runs' converged holds (the fixture's header says how).
    const DELL_MISSES: &str = include_str!("../tests/fixtures/pace-dell-misses-2026-12-08.txt");

    /// What a replayed hold read: the share of readings above their floor,
    /// the runs of such readings by length, the readings' floors, the
    /// refreshes repeated (the pacer's own: a target gap of two or more;
    /// the compositor's: the rest), the mean target-to-glass, the probes,
    /// skips and floor changes, the rises to 3 (and those a probe started
    /// within 2 s before), and the lead at the end.
    #[derive(Debug, Default)]
    #[expect(dead_code, reason = "read through Debug, printed")]
    struct MissShape {
        readings: usize,
        late_share: f64,
        late_runs: std::collections::BTreeMap<usize, usize>,
        floors: std::collections::BTreeMap<i64, usize>,
        repeats_ours: usize,
        repeats_display: usize,
        glass_ms: f64,
        probes: u64,
        skips: u64,
        floor_changes: u64,
        shallow_held: u64,
        shallow_dropped: u64,
        rebases: u64,
        rechecks: u64,
        rises_to_3: usize,
        rises_to_3_after_probe: usize,
        lead_end_us: i64,
        /// The mean call lead of the frames started in the replay, in us.
        lead_us: f64,
        /// The pre-warm's trips, from the start (F-856).
        prewarm_offs: u64,
    }

    /// `sim` warmed for `warm`, then the hold `misses` describe (refreshes
    /// from the hold's start) replayed: its misses at the refreshes from
    /// the next one on, until the hold's refreshes have passed.
    fn replay_misses(mut sim: Sim, warm: u64, refreshes: u64, misses: &[u64]) -> MissShape {
        let t = sim.period;
        while sim.now < BASE + warm {
            sim.run(1);
        }
        let first = BASE + (sim.now - BASE).div_ceil(t) * t + 4 * t;
        sim.missed = misses.iter().map(|&miss| first + miss * t).collect();
        let (f0, r0) = (sim.frames as usize, sim.readings.len());
        let (c0, p0) = (sim.pacer.counts(), sim.probed_at.len());
        let end = first + refreshes * t;
        while sim.now < end {
            sim.run(1);
        }
        let (f1, r1) = (sim.frames as usize, sim.readings.len());
        let counts = sim.pacer.counts();
        let mut shape = MissShape {
            readings: r1 - r0,
            probes: counts.probes - c0.probes,
            skips: counts.skips - c0.skips,
            floor_changes: counts.floor_changes - c0.floor_changes,
            shallow_held: counts.shallow_held - c0.shallow_held,
            shallow_dropped: counts.shallow_dropped - c0.shallow_dropped,
            rebases: counts.rebases - c0.rebases,
            rechecks: counts.rechecks - c0.rechecks,
            lead_end_us: sim.starts.last().expect("a frame").reserve_ns / 1_000,
            prewarm_offs: counts.prewarm_offs,
            ..MissShape::default()
        };
        let mut run = 0;
        let mut floor = None;
        for (at, reading) in sim.readings[r0..r1].iter().enumerate() {
            *shape.floors.entry(reading.floor).or_default() += 1;
            if reading.late > reading.floor {
                run += 1;
            } else if run > 0 {
                *shape.late_runs.entry(run).or_default() += 1;
                run = 0;
            }
            if reading.floor == 3 && floor.is_some_and(|floor| floor < 3) {
                shape.rises_to_3 += 1;
                // The probes' glasses before this reading's, within 2 s.
                let glass = sim.glasses.get(r0 + at).copied().unwrap_or(0);
                shape.rises_to_3_after_probe += usize::from(
                    sim.probed_at[p0..]
                        .iter()
                        .any(|&probe| probe <= glass && glass - probe <= 2_000 * MS),
                );
            }
            floor = Some(reading.floor);
        }
        let late = sim.readings[r0..r1]
            .iter()
            .filter(|reading| reading.late > reading.floor)
            .count();
        shape.late_share = late as f64 / shape.readings.max(1) as f64;
        let mut glass_sum = 0;
        let mut glass_n = 0;
        let mut last: Option<(u64, u64)> = None;
        let leads: i64 = sim.starts[f0..f1]
            .iter()
            .map(|start| start.reserve_ns)
            .sum();
        shape.lead_us = leads as f64 / (f1 - f0).max(1) as f64 / 1_000.0;
        for id in f0..f1 {
            let Some(glass) = sim.frame_glass.get(id).copied().flatten() else {
                continue;
            };
            let target = sim.starts[id].target_ns;
            glass_sum += glass - target;
            glass_n += 1;
            if let Some((last_target, last_glass)) = last {
                let shown = (glass - last_glass + t / 2) / t;
                let aimed = ((target - last_target + t / 2) / t).max(1);
                shape.repeats_ours += (aimed - 1) as usize;
                shape.repeats_display += shown.saturating_sub(aimed) as usize;
            }
            last = Some((target, glass));
        }
        shape.glass_ms = glass_sum as f64 / glass_n.max(1) as f64 / MS as f64;
        shape
    }

    /// The fixture's holds, each as (run, refreshes, late share, misses).
    fn dell_holds() -> Vec<(String, u64, f64, Vec<u64>)> {
        DELL_MISSES
            .lines()
            .filter(|line| !line.starts_with('#'))
            .map(|line| {
                let mut fields = line.split_whitespace();
                let name = fields.next().expect("a run").to_owned();
                let refreshes = fields
                    .next()
                    .expect("refreshes")
                    .parse()
                    .expect("refreshes");
                let late = fields.next().expect("late").parse().expect("late");
                let _frames: u64 = fields.next().expect("frames").parse().expect("frames");
                let misses = fields.map(|miss| miss.parse().expect("a miss")).collect();
                (name, refreshes, late, misses)
            })
            .collect()
    }

    /// The DELL as the 2026-12-08 window run read it: a path that lands a
    /// frame two refreshes after its target, under the GPU-end plan.
    fn dell_path() -> Sim {
        Sim::gpu_end(DELL, 2, 250 * US as i64, 1_300 * US, 1_500 * US).with_drawables(1_100 * US)
    }

    /// F-691 (b): the DELL's compositor misses from the 2026-12-08 window
    /// run, replayed through the pacer on a DELL path two refreshes deep,
    /// read as that run read them: about a quarter of the readings late
    /// (above the floor), most in runs of four (the missed frame and the
    /// three queued behind it, until the skip drains them), and the floor
    /// at 2 on nearly every reading, never 1. Printed with `--nocapture`.
    #[test]
    fn the_dells_misses_replay_as_the_window_read_them() {
        for (name, refreshes, window_late, misses) in dell_holds() {
            let shape = replay_misses(dell_path(), 2_000 * MS, refreshes, &misses);
            println!("{name} (window late {window_late}): {shape:?}");
            let runs: usize = shape.late_runs.values().sum();
            let at_2 = shape.floors.get(&2).copied().unwrap_or(0);
            assert!(
                (0.20..=0.30).contains(&shape.late_share),
                "{name}: {shape:?}"
            );
            let fours = shape.late_runs.get(&4).copied().unwrap_or(0);
            assert!(10 * fours >= 7 * runs, "{name}: {shape:?}");
            assert!(100 * at_2 >= 95 * shape.readings, "{name}: {shape:?}");
            assert_eq!(shape.floors.get(&1), None, "{name}: {shape:?}");
        }
    }

    /// The DELL's misses replayed with its shallow landings (`Sim`'s
    /// `shallow`, from the same window run: a frame planned after an empty
    /// target with nothing queued in front lands a refresh shallower a
    /// quarter of the time, and the next frame does too `next` per mille of
    /// the time) and its arrival (the first 20 refreshes a refresh
    /// shallower), each hold 32 times (seeds `32 block + 1` on, each mixed
    /// with the hold's index, so no two replays share a coin), from 5 s
    /// after the arrival, on a path `depth` deep: summed over the 64
    /// replays. With `next` `None`, no shallow landing after the arrival.
    /// Each replay plays its hold's misses `rounds` times in a row (a
    /// hold is about 15 s); the coins are the refreshes' own, so a longer
    /// replay starts with the shorter one's frames.
    fn dell_shallow_replays(depth: u64, next: Option<u64>, block: u64, rounds: u64) -> MissTotals {
        let mut totals = MissTotals::default();
        for (hold, (_, refreshes, _, misses)) in (1_u64..).zip(dell_holds()) {
            assert!(
                misses.iter().all(|&miss| miss < refreshes),
                "a hold's misses in it"
            );
            let misses: Vec<u64> = (0..rounds)
                .flat_map(|round| misses.iter().map(move |&miss| round * refreshes + miss))
                .collect();
            for seed in 32 * block + 1..=32 * block + 32 {
                let mut sim = dell_path();
                sim.depth = depth;
                sim.deadline = add_signed(depth * DELL.period_ns, 250 * US as i64);
                sim.shallow = next.map(|next| (250, next));
                sim.seed ^= seed.wrapping_mul(0xD1B5_4A32_D192_ED03)
                    ^ hold.wrapping_mul(0xA24B_AED4_963E_E407);
                sim.shallow_until = BASE + 20 * DELL.period_ns;
                totals.add(&replay_misses(sim, 5_000 * MS, rounds * refreshes, &misses));
            }
        }
        totals
    }

    /// [`MissShape`]s summed.
    #[derive(Debug, Default)]
    struct MissTotals {
        replays: usize,
        readings: usize,
        floor_1_readings: usize,
        replays_at_floor_1: usize,
        floor_3_readings: usize,
        repeats_ours: usize,
        repeats_display: usize,
        glass_ms_mean: f64,
        probes: u64,
        floor_changes: u64,
        shallow_held: u64,
        shallow_dropped: u64,
        rebases: u64,
        rechecks: u64,
        rises_to_3: usize,
        rises_to_3_after_probe: usize,
        lead_end_us_mean: f64,
        /// The replays' mean call leads ([`MissShape`]'s `lead_us`), their
        /// mean.
        lead_us_mean: f64,
        prewarm_offs: u64,
    }

    impl MissTotals {
        fn add(&mut self, shape: &MissShape) {
            let n = self.replays as f64;
            self.replays += 1;
            self.readings += shape.readings;
            let at_1 = shape.floors.get(&1).copied().unwrap_or(0);
            self.floor_1_readings += at_1;
            self.replays_at_floor_1 += usize::from(at_1 > 0);
            self.floor_3_readings += shape.floors.get(&3).copied().unwrap_or(0);
            self.repeats_ours += shape.repeats_ours;
            self.repeats_display += shape.repeats_display;
            self.glass_ms_mean = (self.glass_ms_mean * n + shape.glass_ms) / (n + 1.0);
            self.probes += shape.probes;
            self.floor_changes += shape.floor_changes;
            self.shallow_held += shape.shallow_held;
            self.shallow_dropped += shape.shallow_dropped;
            self.rebases += shape.rebases;
            self.rechecks += shape.rechecks;
            self.rises_to_3 += shape.rises_to_3;
            self.rises_to_3_after_probe += shape.rises_to_3_after_probe;
            self.lead_end_us_mean =
                (self.lead_end_us_mean * n + shape.lead_end_us as f64) / (n + 1.0);
            self.lead_us_mean = (self.lead_us_mean * n + shape.lead_us) / (n + 1.0);
            self.prewarm_offs += shape.prewarm_offs;
        }
    }

    /// F-691 (b) and F-758 on the DELL's misses and shallow landings, over
    /// eight seed blocks of 64 replays an arm (printed with `--nocapture`),
    /// each coin its refresh's own (common random numbers,
    /// [`shallow_coin`]) and every replay's seed its own: with the ladder
    /// making the floor it found twice the path's lowest, its rechecks led
    /// deep (F-780 (d)) until two read it unchanged with no re-arm between,
    /// and a landing below it waiting for three readings, few replays touch
    /// a floor of 1 when the next frame lands early 45 % or 60 % of the
    /// time. In every block target to glass is the no-shallow arm's within
    /// 0.1 ms, and the mean call lead, the lead the replays end on, the
    /// replays at floor 1 and the probes are the base's within their
    /// margins. The control: with no shallow landings, nothing reads a
    /// floor of 1. Floor 3 (a path three deep) is not the fix: it costs
    /// every frame a refresh (F-691 (b)'s arm (b)). A replay is about 14 s,
    /// too short to tell this branch's rechecks from the base's (both run
    /// at about 4 s and 12 s):
    /// [`the_dells_long_replays_probe_less_than_the_base`] replays three
    /// times as long.
    ///
    /// The bounds are the branch's base's (3bcdc5e1b, before the recheck
    /// ran once and led deep, given this harness), recorded block by block:
    /// on the same coins, so each block is compared with the base's own
    /// (the pins hold while the harness, its seeds and its coin stay as
    /// they are; a change to them records the base again). There the
    /// replays at floor 1 were 3, 1, 0, 0, 0, 2, 1, 2 at 45 % and 2, 2, 2,
    /// 0, 0, 4, 5, 4 at 60 % (9 and 19 in all), the probes 84 to 135 a
    /// block, and the lead the replays end on 1984 to 2093 us a block. The
    /// margins: one replay a block, two over the eight blocks (R1: the
    /// base's total plus eight let a regression triple this branch's
    /// count); 2 probes a block, a ladder's two or a recheck and its re-run
    /// in one replay of 64 (8 had been set after the result); 5 us of mean
    /// call lead a block, about five frames a replay called 2.5 ms earlier
    /// than the base's (a recheck's three deep frames each are), which the
    /// glass mean cannot see; and 10 us of the end lead a block (a mean of
    /// 64: one replay that ends 0.64 ms higher moves it 10 us), which sees
    /// a deep lead the mean call lead dilutes. This branch reads as many
    /// replays at floor 1 as the base in every block (9 and 19), no more
    /// probes than the base in any block (one fewer in one), the mean call
    /// lead within 3 us of the base's and the end lead within 3.2 us.
    /// Without the guard, every block breaks every bound (up to 13 more
    /// replays at floor 1, the mean call lead 52 to 150 us over); with a
    /// recheck's frame believed below the lowest on one reading (option
    /// (e)), 15 of the 16 blocks break the counts (up to 8 more replays at
    /// floor 1 and 24 more probes); with a recheck's deep lead left on once
    /// it is done, every block breaks the probes and the end lead (68 to
    /// 383 us over), while the mean call lead stays within 6 us.
    #[test]
    fn the_dells_shallow_landings_keep_floor_2() {
        // The base's numbers a block: (next per mille, replays at floor 1,
        // mean call lead in us).
        const BASE: [(u64, [usize; 8], [f64; 8]); 2] = [
            (
                450,
                [3, 1, 0, 0, 0, 2, 1, 2],
                [
                    1_931.79, 1_962.89, 1_894.01, 1_911.48, 1_915.11, 1_929.93, 1_931.12, 1_927.80,
                ],
            ),
            (
                600,
                [2, 2, 2, 0, 0, 4, 5, 4],
                [
                    1_937.22, 1_901.38, 1_914.14, 1_928.96, 1_932.01, 1_996.61, 1_924.80, 1_937.55,
                ],
            ),
        ];
        // The base's probes a block, an arm as in `BASE`.
        const BASE_PROBES: [[u64; 8]; 2] = [
            [112, 93, 90, 101, 84, 105, 102, 109],
            [115, 101, 100, 108, 90, 120, 121, 135],
        ];
        // The base's mean lead the replays end on a block, in us (exact:
        // 64 whole-us leads over 64), an arm as in `BASE`.
        const BASE_LEAD_END: [[f64; 8]; 2] = [
            [
                2_026.562_5,
                2_053.125,
                1_984.375,
                2_003.125,
                2_005.468_75,
                2_023.437_5,
                2_021.093_75,
                2_020.312_5,
            ],
            [
                2_034.375,
                1_992.968_75,
                2_009.375,
                2_021.093_75,
                2_023.437_5,
                2_092.968_75,
                2_021.875,
                2_027.343_75,
            ],
        ];
        const LEAD_MARGIN_US: f64 = 5.0;
        const LEAD_END_MARGIN_US: f64 = 10.0;
        const PROBE_MARGIN: u64 = 2;
        let mut at_floor_1 = [0; 2];
        for (block, index) in (0_u64..).zip(0..8) {
            let clean = dell_shallow_replays(2, None, block, 1);
            println!("block {block}, no shallow landings: {clean:?}");
            assert_eq!(clean.floor_1_readings, 0, "{clean:?}");
            for (arm, (next, floor_1, lead)) in BASE.iter().enumerate() {
                let totals = dell_shallow_replays(2, Some(*next), block, 1);
                println!("block {block}, next {next}: {totals:?}");
                // What a frame costs first: target to glass, then the call
                // lead the glass cannot see; then the counts.
                assert!(
                    totals.glass_ms_mean <= clean.glass_ms_mean + 0.1,
                    "block {block}: {totals:?}"
                );
                assert!(
                    totals.lead_us_mean <= lead[index] + LEAD_MARGIN_US,
                    "block {block}: {totals:?}"
                );
                assert!(
                    totals.lead_end_us_mean <= BASE_LEAD_END[arm][index] + LEAD_END_MARGIN_US,
                    "block {block}: {totals:?}"
                );
                assert!(
                    totals.replays_at_floor_1 <= floor_1[index] + 1,
                    "block {block}: {totals:?}"
                );
                assert!(
                    totals.probes <= BASE_PROBES[arm][index] + PROBE_MARGIN,
                    "block {block}: {totals:?}"
                );
                at_floor_1[arm] += totals.replays_at_floor_1;
            }
        }
        for ((next, floor_1, _), at_floor_1) in BASE.iter().zip(at_floor_1) {
            let most = floor_1.iter().sum::<usize>() + 2;
            assert!(
                at_floor_1 <= most,
                "next {next}: {at_floor_1} replays at floor 1"
            );
        }
        let clean = dell_shallow_replays(2, None, 0, 1);
        let deep = dell_shallow_replays(3, None, 0, 1);
        println!("floor 3: {deep:?}");
        assert!(deep.glass_ms_mean >= clean.glass_ms_mean + 6.0, "{deep:?}");
    }

    /// The replays of [`the_dells_shallow_landings_keep_floor_2`] three
    /// times as long: each hold's misses three times in a row (about 46 s,
    /// past the base's third recheck, 4 + 8 + 16 s after a lowest is set).
    /// The base rechecks a lowest the ladder set on a doubling wait for as
    /// long as frames run; this branch stops after two unchanged readings
    /// with no re-arm between. So in every block it probes less than the
    /// base, and no more replays touch a floor of 1. The base's numbers
    /// are recorded block by block as in that test (3bcdc5e1b, given this
    /// harness): 222 to 293 probes a block. This branch reads 6 to 20 fewer
    /// a block (its rechecks 6 to 19 fewer), and one replay at floor 1
    /// fewer in one block an arm. A lowest brought back over a refuted
    /// lowering is rechecked once (F-805), and that recheck can lower it
    /// again on the DELL's shallow landing: 4 more of the 1024 replays
    /// touch a floor of 1, one block over the base's count by one, each
    /// arm under the base's sum (9 of 10, 18 of 22). So a block may read
    /// one more than the base, an arm no more in all. Printed with
    /// `--nocapture`.
    #[test]
    fn the_dells_long_replays_probe_less_than_the_base() {
        // The base's (next per mille, probes a block, replays at floor 1 a
        // block).
        const BASE_LONG: [(u64, [u64; 8], [usize; 8]); 2] = [
            (
                450,
                [263, 241, 230, 247, 222, 254, 247, 259],
                [3, 2, 0, 0, 0, 2, 1, 2],
            ),
            (
                600,
                [276, 250, 248, 258, 230, 271, 277, 293],
                [4, 3, 2, 0, 0, 4, 5, 4],
            ),
        ];
        for (next, probes, floor_1) in BASE_LONG {
            let mut at_floor_1 = 0;
            for (block, index) in (0_u64..).zip(0..8) {
                let totals = dell_shallow_replays(2, Some(next), block, 3);
                println!("block {block}, next {next}, three rounds: {totals:?}");
                assert!(totals.probes < probes[index], "block {block}: {totals:?}");
                assert!(
                    totals.replays_at_floor_1 <= floor_1[index] + 1,
                    "block {block}: {totals:?}"
                );
                at_floor_1 += totals.replays_at_floor_1;
            }
            assert!(
                at_floor_1 <= floor_1.iter().sum::<usize>(),
                "next {next}: {at_floor_1} replays at floor 1"
            );
        }
    }

    /// Frames from `from` to `to` whose GPU ended after their target: under
    /// [`Sim::gpu_end`] with no need (`need` 0), the frames that missed.
    fn gpu_late(sim: &Sim, from: usize, to: usize) -> Vec<usize> {
        (from..to)
            .filter(|&id| sim.gpu_ends[id] > sim.starts[id].target_ns)
            .collect()
    }

    /// The GPU-end plan (ADR-050) calls each frame from its predicted GPU
    /// time: with E held at 50 us, a GPU step from 1.4 to 1.8 ms moves the
    /// call 0.4 ms earlier once four of the newest eight G-times hold it
    /// (each is known at the next frame's submit, so frames 300 to 304 are
    /// planned before), and only those five end late. The call-lead plan,
    /// its m held at the same 1.45 ms, ends every frame after the step late
    /// (the positive control).
    #[test]
    fn the_gpu_end_plan_moves_the_call_with_a_gpu_step() {
        let run = |plan: PacePlan, fixed: i64| {
            let mut sim = Sim::gpu_end(PANEL, 1, 0, MS, 1_400 * US);
            sim.pacer.set_plan(plan);
            sim.pacer.set_fixed_lead(Some(fixed));
            sim.gpu.push((300, 1_800 * US));
            sim.run(400);
            sim
        };
        let sim = run(PacePlan::GpuEnd, signed_us(50));
        assert!(sim.starts[100..300].iter().all(|start| {
            start.reserve_ns == signed_us(1_450)
                && start.margin_ns == Some(signed_us(50))
                && start.gpu_predicted_ns == Some(1_400 * US)
                && !start.lead_held
        }));
        assert!(
            sim.starts[305..]
                .iter()
                .all(|start| start.reserve_ns == signed_us(1_850)),
            "{:?}",
            &sim.starts[300..310]
        );
        assert_eq!(gpu_late(&sim, 0, 400), (300..305).collect::<Vec<_>>());

        let control = run(PacePlan::Call, signed_us(1_450));
        assert!(
            control
                .starts
                .iter()
                .all(|start| start.reserve_ns == signed_us(1_450))
        );
        assert_eq!(gpu_late(&control, 0, 400), (300..400).collect::<Vec<_>>());
    }

    /// E is learned on the GPU end: anchored where the first frame planned
    /// from a prediction calls at the 1.5 ms start (E = 1.5 − 1.4 ms), it
    /// steps down 50 us a 120 clean frames to the path's edge (a GPU end
    /// 0.3 ms after the target still lands), misses once past it, steps up
    /// 100 us (added, not a quarter: E is negative), and settles one step
    /// above the miss. Frames planned cold or at the ceiling count no clean
    /// frame.
    #[test]
    fn e_is_learned_down_to_the_gpus_edge() {
        let mut sim = Sim::gpu_end(PANEL, 1, -signed_us(300), MS, 1_400 * US);
        sim.run(1_500);
        let held = sim
            .starts
            .iter()
            .take_while(|start| start.lead_held)
            .count();
        assert!(
            (8..=12).contains(&held),
            "{held} frames before the first warm one"
        );
        assert_eq!(sim.starts[held].margin_ns, Some(signed_us(100)));
        assert_eq!(sim.starts[held].reserve_ns, signed_us(1_500));
        let reserve = sim.pacer.reserve();
        let entry = reserve.report().entries[0].expect("the panel's entry");
        assert_eq!(entry.key().path, PacePath::WINDOWED);
        assert_eq!(reserve.reserve_ns(), Some(-signed_us(250)));
        let counts = entry.counts();
        assert_eq!((counts.steps_down, counts.steps_up), (9, 1), "{counts:?}");
        assert_eq!(
            entry.miss_level(),
            Some(Duration::ZERO),
            "-350 us reads as zero"
        );
        sim.run(1_300);
        assert_eq!(sim.pacer.reserve().reserve_ns(), Some(-signed_us(300)));
        let last = sim.starts.last().expect("a frame");
        assert_eq!(last.reserve_ns, signed_us(1_100), "E + g_hat");
    }

    /// A frame after idle is planned cold, at the 1.5 ms start, and moves
    /// nothing: a burst's first frame after a rest takes the GPU longer. The
    /// next frame is warm again. A heavy window's is led no shorter than
    /// its warm lead. The call-lead plan has no cold frame (the positive
    /// control).
    #[test]
    fn a_frame_after_idle_is_planned_cold() {
        let mut sim = Sim::gpu_end(PANEL, 1, 0, MS, 1_400 * US);
        sim.pacer.set_fixed_lead(Some(signed_us(50)));
        sim.run(200);
        let (_, idle) = sim.after_idle(500 * MS);
        assert_eq!(
            (idle.reserve_ns, idle.lead_held, idle.margin_ns),
            (signed_us(1_500), true, Some(signed_us(50)))
        );
        sim.run(2);
        let next = sim.starts.last().expect("a frame");
        assert_eq!((next.reserve_ns, next.lead_held), (signed_us(1_450), false));

        // A heavy window's (E + g_hat 3.05 ms, past the start) is led no
        // shorter than its warm lead, held: after a rest the GPU takes
        // longer, not shorter (F-508 council C-2).
        let mut heavy = Sim::gpu_end(PANEL, 1, 0, MS, 3_000 * US);
        heavy.pacer.set_fixed_lead(Some(signed_us(50)));
        heavy.run(200);
        let (_, idle) = heavy.after_idle(500 * MS);
        assert_eq!(
            (idle.reserve_ns, idle.lead_held, idle.margin_ns),
            (signed_us(3_050), true, Some(signed_us(50)))
        );

        let mut control = Sim::gpu_end(PANEL, 1, 0, MS, 1_400 * US);
        control.pacer.set_plan(PacePlan::Call);
        control.pacer.set_fixed_lead(Some(signed_us(1_450)));
        control.run(200);
        let (_, idle) = control.after_idle(500 * MS);
        assert_eq!((idle.reserve_ns, idle.lead_held), (signed_us(1_450), false));
    }

    /// Full screen is another path: its own key and E, and the G-times
    /// start again (frames are cold until eight are known); back on the
    /// desktop the windowed key's E is where it was.
    #[test]
    fn each_path_keeps_its_own_e() {
        let mut sim = Sim::gpu_end(PANEL, 1, -signed_us(300), MS, 1_400 * US);
        sim.run(1_500);
        let windowed = sim.pacer.reserve().reserve_ns();
        assert_eq!(windowed, Some(-signed_us(250)));
        let full_screen = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        sim.pacer.set_path(full_screen);
        assert_eq!(sim.pacer.gpu_prediction(), None);
        assert_eq!(
            sim.pacer.reserve().report().current.map(|key| key.path),
            Some(full_screen)
        );
        let from = sim.starts.len();
        sim.run(30);
        let held = sim.starts[from..]
            .iter()
            .take_while(|start| start.lead_held)
            .count();
        assert!((8..=12).contains(&held), "{held}");
        let warm = sim.starts[from + held];
        assert_eq!(warm.margin_ns, Some(signed_us(100)), "a new key's anchor");
        sim.pacer.set_path(PacePath::WINDOWED);
        let from = sim.starts.len();
        sim.run(30);
        assert!(
            sim.starts[from..]
                .iter()
                .filter(|start| !start.lead_held)
                .all(|start| start.margin_ns == windowed)
        );
        assert_eq!(sim.pacer.reserve().reserve_ns(), windowed);
    }

    /// A path change, or a plan change, holds the frames planned on the key
    /// it leaves (the started frame and those waiting for their readings):
    /// their landings move nothing on the new key, not even a miss of one
    /// held at the old key's call minimum. The G-times of frames called before it
    /// join neither the new path's prediction nor its count of eight, though
    /// a frame waiting for its reading still takes its own; the next frame's
    /// G-time joins (the positive control).
    #[test]
    fn a_path_change_holds_the_frames_in_flight() {
        let mut sim = Sim::gpu_end(PANEL, 1, 0, MS, 1_400 * US);
        sim.run(100);
        let in_flight = |pacer: &Pacer| -> Vec<(u64, bool)> {
            pacer
                .unread
                .iter()
                .flatten()
                .map(|frame| (frame.id, frame.lead.held))
                .collect()
        };
        let before = in_flight(&sim.pacer);
        assert!(
            !before.is_empty() && before.iter().all(|&(_, held)| !held),
            "{before:?}"
        );
        // As if their leads were held at the windowed key's minimum.
        for frame in sim.pacer.unread.iter_mut().flatten() {
            frame.lead.held_at_minimum = true;
        }
        if let Some(pending) = sim.pacer.pending.as_mut() {
            pending.lead.held_at_minimum = true;
        }
        sim.pacer.set_path(PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        });
        let after = in_flight(&sim.pacer);
        assert!(after.iter().all(|&(_, held)| held), "{after:?}");
        assert!(
            sim.pacer
                .unread
                .iter()
                .flatten()
                .all(|frame| !frame.lead.held_at_minimum),
            "no longer this key's minimum"
        );
        assert!(
            sim.pacer
                .pending
                .is_some_and(|pending| pending.lead.held && !pending.lead.held_at_minimum)
        );
        let newest = sim.frames - 1;
        sim.pacer.on_gpu_time(newest, 9 * MS);
        assert_eq!(sim.pacer.gpu.pushed(), 0, "the old path's G-time");
        let frame = sim
            .pacer
            .unread
            .iter()
            .flatten()
            .find(|frame| frame.id == newest)
            .expect("the newest waits for its reading");
        assert_eq!(frame.gpu_ns, Some(9 * MS));
        sim.pacer.on_gpu_time(newest + 1, 1_400 * US);
        assert_eq!(sim.pacer.gpu.pushed(), 1, "the new path's");

        // A plan change holds them too.
        let mut plan = Sim::gpu_end(PANEL, 1, 0, MS, 1_400 * US);
        plan.run(100);
        plan.pacer.set_plan(PacePlan::OneSided);
        let after = in_flight(&plan.pacer);
        assert!(
            !after.is_empty() && after.iter().all(|&(_, held)| held),
            "{after:?}"
        );
    }

    /// A tour of paths on the DELL's sim, the desktop a refresh deeper than
    /// full screen. The window opens on `legs[0]`'s path and runs its
    /// frames; each later leg moves it there (with `change`, the pacer is
    /// told) and runs its frames. Each later leg's startup probes and its
    /// other probes. With `change`, each leg ends at its path's floor.
    fn path_tour(sim: &mut Sim, legs: &[(PacePath, u64)], change: bool) -> Vec<(u64, u64)> {
        let deeper = |path: PacePath| u64::from(!path.full_screen);
        let (first, frames) = legs[0];
        if change {
            sim.pacer.set_path(first);
        }
        sim.deadline += deeper(first) * DELL.period_ns;
        sim.run(frames);
        let mut read = Vec::new();
        let mut was = first;
        for &(path, frames) in &legs[1..] {
            let counts = sim.pacer.counts();
            if change {
                sim.pacer.set_path(path);
            }
            sim.deadline =
                sim.deadline + deeper(path) * DELL.period_ns - deeper(was) * DELL.period_ns;
            was = path;
            sim.run(frames);
            if change {
                assert_eq!(sim.pacer.floor(), Some(1 + deeper(path) as i64), "{path:?}");
            }
            let now = sim.pacer.counts();
            let startup = now.startup_probes - counts.startup_probes;
            read.push((startup, now.probes - counts.probes - startup));
        }
        read
    }

    /// F-708: the lowest floor is the path's. The DELL's path reads floor
    /// 1 in full screen and 2 on the desktop, a refresh deeper. On both
    /// plans: the window opens in full screen; on the desktop the first
    /// time, a path not read on the grid yet, it runs startup probes and
    /// their confirmation; back in full screen it takes back its own floor
    /// 1 (its first frames, queued a refresh behind the desktop's last,
    /// read 2, and one probe drains that queue, as on any path); back on
    /// the desktop it takes back its 2 and is not probed for a minute.
    /// A full-screen leg whose lowest is above 0 also holds its two
    /// full-screen rechecks (F-1078 C4a, a second and two more after its
    /// start or return), which read it unchanged and end.
    /// Opening on the desktop, a first trip into full screen too short for
    /// its startup probes' confirmation keeps nothing: the next trip
    /// starts with startup probes again. Into full screen they are three
    /// (the first drains the queue a refresh shallower path leaves, two
    /// find nothing more), onto the desktop two. The control: the same depths
    /// with no path change probe the desktop's floor twice, which makes it
    /// the lowest (F-758), then recheck it twice in the leg, which read it
    /// unchanged; in full screen, a refresh shallower with no path change
    /// to say so, nothing probes again (the recheck is done), and the
    /// frames stay a refresh deep, as on the desktop's next leg. A display
    /// move forgets every path's floor.
    #[test]
    fn the_lowest_floor_is_the_paths() {
        let full = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        let desktop = PacePath::WINDOWED;
        let legs = [
            (full, 400),
            (desktop, 10_000),
            (full, 10_000),
            (desktop, 10_000),
        ];
        for gpu_end in [false, true] {
            let mut sim = if gpu_end {
                Sim::gpu_end(DELL, 1, 250 * US as i64, 600 * US, 300 * US)
            } else {
                dell(600 * US)
            };
            let read = path_tour(&mut sim, &legs, true);
            assert_eq!(read, [(2, 1), (0, 3), (0, 0)], "GPU-end plan: {gpu_end}");
            assert_eq!(sim.pacer.path_bases.iter().flatten().count(), 2);
            sim.pacer.follow(LG);
            assert_eq!(sim.pacer.path_bases, [None; PATH_BASES]);
        }
        let mut sim = dell(600 * US);
        let read = path_tour(
            &mut sim,
            &[
                (desktop, 400),
                (full, 20),
                (desktop, 10_000),
                (full, 10_000),
                (desktop, 10_000),
            ],
            true,
        );
        assert_eq!(read, [(3, 0), (0, 0), (3, 3), (0, 0)], "{read:?}");
        let mut control = dell(600 * US);
        let read = path_tour(&mut control, &legs, false);
        assert_eq!(read, [(0, 4), (0, 0), (0, 0)], "one path: {read:?}");
    }

    /// F-708: the frames in flight at a path change (the waiting plan's
    /// and those waiting for their readings) are the old path's. Their
    /// readings move no floor and nothing in the reserve
    /// ([`Landing::Off`]), and report the floor as it was; the first frame
    /// planned on the new path starts its floor.
    #[test]
    fn a_path_change_reads_the_frames_in_flight_for_no_floor() {
        let mut sim = dell(600 * US);
        sim.run(400);
        assert_eq!(sim.pacer.floor(), Some(1));
        let unread = sim.unread();
        assert!(unread >= 1, "{unread}");
        assert!(matches!(
            sim.pacer.decide(sim.now, WORK),
            PaceDecision::WaitUntil(_)
        ));
        assert!(sim.pacer.plan.is_some(), "a plan waits");
        let late_before = sim.pacer.counts().late_readings;
        sim.pacer.set_path(PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        });
        assert_eq!(sim.pacer.floor(), Some(1), "the old path's, till then");
        // The new path is a refresh deeper; the frames called before the
        // change land at 1, the waiting plan's frame, called after it, at 2.
        sim.deadline += DELL.period_ns;
        let from = sim.readings.len();
        sim.run(40);
        let read = &sim.readings[from..];
        assert!(read.len() > unread + 1, "{read:?}");
        let (old, new) = read.split_at(unread + 1);
        assert!(
            old.iter()
                .all(|reading| reading.landing == Landing::Off && reading.floor == 1),
            "{read:?}"
        );
        assert!(
            old[..unread].iter().all(|reading| reading.late == 1),
            "{read:?}"
        );
        // The new path's first frame is read; the startup probes it starts
        // leave frames queued behind them, read for nothing as on any path.
        assert!(
            new.iter()
                .all(|reading| reading.late == 2 && reading.floor == 2),
            "{read:?}"
        );
        assert_ne!(new[0].landing, Landing::Off, "{read:?}");
        assert_eq!(sim.pacer.floor(), Some(2));
        assert_eq!(
            sim.pacer.counts().late_readings,
            late_before,
            "none read late against the old path's floor"
        );
    }

    /// `a_probe_due_at_a_path_change_is_dropped`'s path a refresh deeper,
    /// after 400 frames.
    fn a_refresh_deeper(sim: &mut Sim) {
        sim.run(400);
        sim.deadline += DELL.period_ns;
    }

    /// `a_probe_due_at_a_path_change_is_dropped`'s startup probe due, then
    /// its skip taken by the next frame's start (`rest` false) or dropped
    /// by a frame after idle.
    fn startup_spent(sim: &mut Sim, rest: bool) {
        sim.stop = Some(|pacer| pacer.probe_due == Some(ProbeKind::Startup));
        sim.run(20_000);
        assert!(sim.stopped, "a startup probe due (rest {rest})");
        sim.stop = None;
        sim.stopped = false;
        let dropped = sim.pacer.counts().dropped_after_idle;
        if rest {
            let (_, start) = sim.after_idle(500 * MS);
            assert!(sim.pacer.pending.is_some_and(|p| p.after_idle), "{start:?}");
            assert!(sim.pacer.counts().dropped_after_idle > dropped);
        } else {
            sim.run(1);
            assert_eq!(sim.pacer.counts().dropped_after_idle, dropped);
        }
        assert_eq!(
            (sim.pacer.skip_due, sim.pacer.probe_due),
            (0, None),
            "rest {rest}: spent"
        );
    }

    /// F-708: a probe due when the path changes tested the path left: it
    /// is dropped (counted with the skips dropped after idle), and the next
    /// frame aims at the next refresh. Startup, confirming and ladder
    /// probes and rechecks alike; the ladder's gap, its due time and the
    /// probed mark start again. A recheck tests a lowest floor already
    /// settled: the path left keeps it. A skip a late reading asked for
    /// drains a queue in front, whatever the path: it is kept. So is one
    /// asked for after a startup probe was spent by its frame's start, or
    /// dropped by a frame after idle: neither leaves the skip marked a
    /// startup probe (F-508 on F-710, gap check finding 4). Each also while
    /// a plan the skip moved waits (F-509, [`a_path_change_in_the_skips_wait`]).
    #[test]
    fn a_probe_due_at_a_path_change_is_dropped() {
        let full = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        // Its name, the run before it, and when the run stops.
        type Case = (&'static str, fn(&mut Sim), fn(&Pacer) -> bool);
        let cases: [Case; 7] = [
            (
                "startup",
                |_| {},
                |pacer| pacer.probe_due == Some(ProbeKind::Startup),
            ),
            (
                "confirming",
                |_| {},
                |pacer| pacer.probe_due == Some(ProbeKind::Confirm),
            ),
            ("ladder", a_refresh_deeper, |pacer| {
                pacer.probe_due == Some(ProbeKind::Ladder)
                    && pacer.probe_gap_ns > PROBE_FIRST_GAP_NS
            }),
            ("recheck", a_refresh_deeper, |pacer| {
                pacer.probe_due == Some(ProbeKind::Recheck)
            }),
            ("drain", a_refresh_deeper, |pacer| {
                pacer.skip_due > 0 && pacer.probe_due.is_none()
            }),
            (
                "drain after a startup probe's start",
                |sim| {
                    startup_spent(sim, false);
                    a_refresh_deeper(sim);
                },
                |pacer| {
                    pacer.skip_due > 0
                        && !matches!(
                            pacer.probe_due,
                            Some(ProbeKind::Ladder | ProbeKind::Confirm)
                        )
                },
            ),
            (
                "drain after a startup probe dropped after idle",
                |sim| {
                    startup_spent(sim, true);
                    a_refresh_deeper(sim);
                },
                |pacer| {
                    pacer.skip_due > 0
                        && !matches!(
                            pacer.probe_due,
                            Some(ProbeKind::Ladder | ProbeKind::Confirm)
                        )
                },
            ),
        ];
        for ((name, setup, due), gpu_end) in cases
            .into_iter()
            .flat_map(|case| [(case, false), (case, true)])
        {
            let mut sim = if gpu_end {
                Sim::gpu_end(DELL, 1, 250 * US as i64, 600 * US, 800 * US)
            } else {
                dell(600 * US)
            };
            let name = &format!("{name}{}", if gpu_end { ", GPU-end" } else { "" });
            assert_eq!(sim.pacer.plan_kind == PacePlan::GpuEnd, gpu_end, "{name}");
            setup(&mut sim);
            sim.stop = Some(due);
            sim.run(20_000);
            assert!(sim.stopped, "{name}: due");
            sim.stop = None;
            sim.stopped = false;
            let kept = name.starts_with("drain");
            a_path_change_in_the_skips_wait(name, &sim, full, kept);
            let skip = sim.pacer.skip_due;
            let dropped = sim.pacer.counts().dropped_after_idle;
            sim.pacer.set_path(full);
            assert_eq!(
                (sim.pacer.skip_due, sim.pacer.counts().dropped_after_idle),
                if kept {
                    (skip, dropped)
                } else {
                    (0, dropped + 1)
                },
                "{name}"
            );
            if !kept {
                assert_eq!(skip, 1, "{name}");
                assert_eq!(sim.pacer.probe_due, None, "{name}");
                assert_eq!(
                    (
                        sim.pacer.probe_at,
                        sim.pacer.probe_gap_ns,
                        sim.pacer.floor_probed,
                        sim.pacer.confirm_at
                    ),
                    (None, PROBE_FIRST_GAP_NS, false, None),
                    "{name}"
                );
                // The full-screen path kept no lowest: nothing to recheck.
                assert_eq!(sim.pacer.recheck, None, "{name}");
            }
            if name.starts_with("recheck") {
                assert!(sim.pacer.path_bases.contains(&Some((
                    PacePath::WINDOWED,
                    2,
                    Some(Recheck::ARMED)
                ))));
            }
            let from = sim.starts.len();
            sim.run(1);
            let gap = sim.starts[from].target_ns - sim.starts[from - 1].target_ns;
            let repeats = if kept { skip } else { 0 };
            assert_eq!(gap, (1 + repeats) * DELL.period_ns, "{name}");
        }
    }

    /// `a_probe_due_at_a_path_change_is_dropped`'s case `name` (`kept`: a
    /// reading's skip, not a probe's) while the plan its skip moved waits
    /// (F-509), decided twice (the second solves the held plan again), with
    /// a change to `path` at four points of the wait (at once, at the start
    /// the plan had before the probe, mid-wait and a millisecond before its
    /// start; F-508 council F2, round 2) and every 250 us across it and a
    /// refresh past it (F-508 council round 3). A kept skip keeps its
    /// plan. A
    /// dropped probe's plan moves back by the refreshes its skip moved it,
    /// and the frame aims at the earliest of: the target it had before the
    /// probe while that start is on time, the plan as it was (the old
    /// path's lead) while its start is on time, and a plan from the clock,
    /// led on the new path. The plan as it was is taken back by the late
    /// wake, with no replan counted, and starts at once if it was planned
    /// again before (rule 1); from the clock alone, the wait's last
    /// 3/4 T - m lands a refresh later. A plan moved twice (by hand: a
    /// held plan's skip can move it a refresh more after a half-refresh
    /// re-anchor) is taken back only where it is no later than the
    /// clock's; one off the grid by microseconds (a re-anchor's jitter) is
    /// taken back on a tie with the clock's, the same refresh. A startup
    /// probe's frame changed at once is on the next refresh. A recheck's path keeps its lowest floor, as rechecked.
    fn a_path_change_in_the_skips_wait(name: &str, sim: &Sim, path: PacePath, kept: bool) {
        let mut waiting = sim.pacer.clone();
        let t = waiting.grid().period_ns();
        let newest = waiting.last_target_ns.expect("a frame");
        for at in [sim.now, sim.now + US] {
            let PaceDecision::WaitUntil(_) = waiting.decide(at, WORK) else {
                panic!("{name}: a plan aimed past the skip waits");
            };
        }
        let held = waiting.plan.expect("held");
        assert!(held.skip_moved > 0, "{name}");
        let unmoved = held.target_ns - u64::from(held.skip_moved) * t;
        let unmoved_start = held.start_ns - u64::from(held.skip_moved) * t;
        let tolerance = PACE_MAX_SPIN_NS.max(WORK / 2);
        let points = [
            sim.now + US,
            unmoved_start.max(sim.now + US),
            (sim.now + held.start_ns) / 2,
            held.start_ns - MS,
        ]
        .into_iter()
        .chain((sim.now + US..held.start_ns).step_by(250 * US as usize))
        // A kept plan woken past its start plans again; one taken back is
        // taken only while its start is on time.
        .chain(
            (held.start_ns..held.start_ns + t)
                .step_by(250 * US as usize)
                .filter(|_| !kept),
        );
        // Where each of the three wins; the plan moved twice; jitter ties.
        let (mut unmoved_won, mut kept_won, mut clock_won) = (0, 0, 0);
        let (mut twice_kept, mut twice_bounded, mut ties) = (0, 0, 0);
        for at in points {
            let before_us = (i128::from(held.start_ns) - i128::from(at)) / i128::from(US);
            let case = format!("{name}, {before_us} us before its start");
            let mut pacer = waiting.clone();
            pacer.set_path(path);
            if name.starts_with("recheck") {
                // A recheck tests a lowest floor already settled: the path
                // left keeps it, as rechecked, while the recheck's plan
                // waits too (F-691 (b) on F-509).
                assert!(
                    pacer
                        .path_bases
                        .contains(&Some((PacePath::WINDOWED, 2, Some(Recheck::ARMED)))),
                    "{case}: kept as rechecked"
                );
            }
            let mut fresh = pacer.clone();
            fresh.plan = None;
            let clock = by_hand(&mut fresh, at, None).target_ns;
            let mut woken = pacer.clone();
            let (replans, restores_before) = (pacer.counts().replans, pacer.counts().restores);
            let target = by_hand(&mut pacer, at, None).target_ns;
            // A wake restores the plan or plans it again at most once.
            let restored = pacer.counts().restores - restores_before;
            let woke = restored + pacer.counts().replans - replans;
            assert!(woke <= 1, "{case}: one restore or replan at most");
            if kept {
                assert_eq!(target, held.target_ns, "{case}: kept");
                continue;
            }
            assert_eq!(held.skip_moved, 1, "{case}");
            let on_time = at <= unmoved_start + tolerance;
            let kept_on_time = at <= held.start_ns + tolerance;
            let earliest = [
                on_time.then_some(unmoved),
                kept_on_time.then_some(held.target_ns),
                Some(clock),
            ]
            .into_iter()
            .flatten()
            .min()
            .expect("the clock's");
            assert_eq!(target, earliest, "{case}: the earliest of the three");
            assert!(target <= clock, "{case}: never later than the clock's");
            if on_time && target == unmoved {
                unmoved_won += 1;
                assert_eq!(
                    restored, 0,
                    "{case}: the plan before the move is no restore"
                );
            } else if target < clock {
                // The late wake took the plan back as it was: no replan,
                // and woken late again it is planned as a first late wake.
                kept_won += 1;
                assert_eq!(pacer.counts().replans, replans, "{case}: no replan");
                assert_eq!(restored, 1, "{case}: counted as a restore");
                if at < held.start_ns {
                    let PaceDecision::WaitUntil(start) = woken.decide(at, WORK) else {
                        panic!("{case}: the plan taken back waits for its start");
                    };
                    let back = woken.plan.expect("held again");
                    assert_eq!(
                        (start, back.target_ns, back.replanned, back.moved_back),
                        (held.start_ns, held.target_ns, false, 0),
                        "{case}: taken back"
                    );
                    // Planned again before the move, it starts at once.
                    let mut again = pacer_at(&waiting, path, |plan| plan.replanned = true);
                    let PaceDecision::Start(start) = again.decide(at, WORK) else {
                        panic!("{case}: planned again, it starts at once");
                    };
                    assert_eq!(start.target_ns, held.target_ns, "{case}: at once");
                }
            } else {
                // A plan taken back can be on the clock's own target, so
                // either counts here.
                clock_won += 1;
            }
            if at == sim.now + US && name.starts_with("startup") {
                assert_eq!(target, newest + t, "{case}: the next refresh");
            }
            if !kept {
                let (taken, bounded, tie) = moved_on_both(&case, &waiting, path, at);
                twice_kept += usize::from(taken);
                twice_bounded += usize::from(bounded);
                ties += usize::from(tie);
            }
        }
        if !kept {
            eprintln!(
                "{name}: unmoved {unmoved_won}, kept {kept_won}, clock {clock_won}; \
                 moved twice: kept {twice_kept}, bounded {twice_bounded}; ties taken {ties}"
            );
            assert!(kept_won > 0, "{name}: the late wake took a plan back");
            assert!(
                twice_bounded > 0,
                "{name}: the clock bounded a plan moved twice"
            );
            assert!(ties > 0, "{name}: a tie by jitter was taken back");
        }
    }

    /// [`moved_on`] twice: the waiting plan moved a refresh more (a held
    /// plan's skip can move it again after a half-refresh re-anchor),
    /// whether it was taken back or bounded by the clock's; and moved by
    /// 20 us (a re-anchor by microseconds leaves its target off the grid),
    /// whether it was taken back on a tie.
    fn moved_on_both(case: &str, waiting: &Pacer, path: PacePath, at: u64) -> (bool, bool, bool) {
        let t = waiting.grid().period_ns();
        let (taken, bounded, _) = moved_on(case, waiting, path, at, |plan| {
            plan.target_ns += t;
            plan.start_ns += t;
            plan.call_ns += t;
            plan.skip_moved += 1;
        });
        let (.., tie) = moved_on(case, waiting, path, at, |plan| {
            plan.target_ns += 20 * US;
            plan.start_ns += 20 * US;
            plan.call_ns += 20 * US;
        });
        (taken, bounded, tie)
    }

    /// [`a_path_change_in_the_skips_wait`]'s waiting plan with `edit`
    /// applied, changed to `path` at `at`: the frame takes the moved-back
    /// plan while its start is on time; else the plan as it was while its
    /// start is on time and its target is no later than the clock's plan's
    /// with an eighth of a refresh of slack (one refresh, off by grid
    /// jitter); else the clock's plan. Returns whether the plan as it was
    /// was taken back, whether the clock's bounded it, and whether it was
    /// taken back on a tie (later than the clock's by less than the slack).
    fn moved_on(
        case: &str,
        waiting: &Pacer,
        path: PacePath,
        at: u64,
        edit: impl FnOnce(&mut Plan),
    ) -> (bool, bool, bool) {
        let t = waiting.grid().period_ns();
        let mut moved = waiting.clone();
        edit(moved.plan.as_mut().expect("held"));
        let held = moved.plan.expect("held");
        let back = u64::from(held.skip_moved) * t;
        let tolerance = PACE_MAX_SPIN_NS.max(WORK / 2);
        let mut pacer = pacer_at(&moved, path, |_| {});
        let mut fresh = pacer.clone();
        fresh.plan = None;
        let clock = by_hand(&mut fresh, at, None).target_ns;
        let target = by_hand(&mut pacer, at, None).target_ns;
        let on_time = at <= held.start_ns - back + tolerance;
        let as_was = at <= held.start_ns + tolerance && held.target_ns <= clock + t / 8;
        let want = if on_time {
            held.target_ns - back
        } else if as_was {
            held.target_ns
        } else {
            clock
        };
        assert_eq!(target, want, "{case}, the plan moved on");
        assert!(target <= clock + t / 8, "{case}: no later than the clock's");
        let taken = !on_time && as_was;
        let bounded = !on_time && at <= held.start_ns + tolerance && !as_was;
        (taken, bounded, taken && held.target_ns > clock)
    }

    /// `waiting`'s pacer, `edit` applied to its held plan, changed to
    /// `path`.
    fn pacer_at(waiting: &Pacer, path: PacePath, edit: impl FnOnce(&mut Plan)) -> Pacer {
        let mut pacer = waiting.clone();
        edit(pacer.plan.as_mut().expect("held"));
        pacer.set_path(path);
        pacer
    }

    /// F-508 on F-710 (council round 3): on the panel at floor 0 (the
    /// after-idle edge two refreshes and an eighth on), with the grid's
    /// anchor half a refresh off the previous target, a startup probe's
    /// skip of one moves the next frame past the edge: its plan is led
    /// after idle. A path change while it waits drops the probe and the
    /// plan with it (moved back, it would keep a cold lead on a target no
    /// longer after idle): the frame is the clock's.
    #[test]
    fn a_probe_skip_led_after_idle_goes_at_a_path_change() {
        let full = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        let mut sim = Sim::new(PANEL, 0, 250 * US as i64, 600 * US);
        sim.run(400);
        let mut pacer = sim.pacer.clone();
        let floor = pacer.floor();
        assert_eq!((floor, PANEL.drawables()), (Some(0), 2));
        let t = pacer.grid().period_ns();
        let last = pacer.last_target_ns.expect("a frame");
        let anchor = pacer.grid().anchor_ns().expect("an anchor");
        assert_eq!((last - anchor) % t, 0);
        pacer.grid.observe(anchor + t / 2);
        pacer.plan = None;
        pacer.skip_due = 0;
        pacer.probe_due = None;
        pacer.check = None;
        pacer.startup_probe();
        let at = sim.now + US;
        let PaceDecision::WaitUntil(_) = pacer.decide(at, WORK) else {
            panic!("a plan past the probe's skip waits");
        };
        let held = pacer.plan.expect("held");
        assert_eq!(
            (held.after_idle, held.skip_moved, held.target_ns),
            (true, 1, last + 5 * t / 2)
        );
        pacer.set_path(full);
        assert!(pacer.plan.is_none(), "the plan led after idle goes");
        let mut fresh = pacer.clone();
        let clock = by_hand(&mut fresh, at, None);
        let start = by_hand(&mut pacer, at, None);
        assert_eq!(start.target_ns, clock.target_ns, "the clock's frame");
        assert_eq!(start.target_ns, last + 3 * t / 2, "the next refresh");
    }

    /// F-708: a path keeps its lowest floor only once its startup probes
    /// and their confirmation have run and no skip is draining (the
    /// confirmation's reading could still lower it). Left sooner, before
    /// the confirmation or with its skip applied and its reading still
    /// out, it keeps none: back on it, the window runs startup probes
    /// again.
    #[test]
    fn a_path_left_unsettled_keeps_no_floor() {
        let full = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        let stops: [fn(&Pacer) -> bool; 2] = [
            |pacer| pacer.confirm_at.is_some(),
            |pacer| pacer.probe_due == Some(ProbeKind::Confirm),
        ];
        for (case, stop) in stops.into_iter().enumerate() {
            let mut sim = dell(600 * US);
            sim.stop = Some(stop);
            sim.run(2_000);
            assert!(sim.stopped, "case {case}");
            sim.stop = None;
            sim.stopped = false;
            if case == 1 {
                sim.run(1);
                assert!(
                    sim.pacer.confirm_at.is_none() && sim.pacer.judge_from.is_some(),
                    "the confirmation's skip applied, its reading out"
                );
            }
            sim.pacer.set_path(full);
            assert_eq!(sim.pacer.path_bases, [None; PATH_BASES], "case {case}");
            sim.run(400);
            let startup = sim.pacer.counts().startup_probes;
            sim.pacer.set_path(PacePath::WINDOWED);
            sim.run(400);
            assert!(
                sim.pacer.counts().startup_probes > startup,
                "case {case}: the desktop starts again"
            );
        }
    }

    /// F-708 mid-drain (F-691 (b) release check): a path left while a
    /// reading's skip drains keeps a lowest floor the ladder set (its
    /// rechecks read it again), in place of the older, lower one it kept
    /// before. A lowest the startup probes set is not kept then; an older
    /// lowest other than it goes, one equal to it stays.
    #[test]
    fn a_path_left_mid_drain_keeps_a_ladder_set_lowest() {
        let full = PacePath {
            full_screen: true,
            ..PacePath::WINDOWED
        };
        // Set by the ladder, the path's older lowest, its slot after.
        for (ladder, older, after) in [
            (true, 1, Some((PacePath::WINDOWED, 2, Some(Recheck::ARMED)))),
            (false, 1, None),
            (false, 2, Some((PacePath::WINDOWED, 2, None))),
        ] {
            let case = format!("ladder {ladder}, older {older}");
            let mut sim = dell_path();
            while sim.now < BASE + 2_000 * MS {
                sim.run(1);
            }
            assert_eq!((sim.pacer.base, sim.pacer.confirm_at), (Some(2), None));
            sim.pacer.path_bases = [None; PATH_BASES];
            sim.pacer.path_bases[0] = Some((PacePath::WINDOWED, older, None));
            sim.pacer.recheck = ladder.then_some(Recheck::ARMED);
            // A late reading's skip, draining.
            sim.pacer.skip_due = 1;
            sim.pacer.judge_from = sim.pacer.last_target_ns;
            assert!(sim.pacer.judge_from.is_some());
            sim.pacer.set_path(full);
            let kept: Vec<_> = sim.pacer.path_bases.iter().flatten().copied().collect();
            assert_eq!(kept, Vec::from_iter(after), "{case}");
        }
    }

    /// A lead held at the call minimum carries its mark from the plan to
    /// the judge. With E learned at -250 us on a 1.4 ms GPU, the G-time
    /// falls to 0.2 ms: E + g_hat is under the 500 us minimum, and each
    /// frame is called at the minimum. One frame's GPU then takes 0.65 ms
    /// (under the GPU-miss excess) and ends after its target, below every
    /// clean lead: E's miss, and E steps up 100 us. The same frame, held by
    /// a path change and back while it is in flight, is no longer the
    /// key's minimum: E stays.
    #[test]
    fn a_miss_held_at_the_minimum_steps_e_through_the_pacer() {
        let held_miss = |away: bool| {
            let mut sim = Sim::gpu_end(PANEL, 1, -signed_us(300), MS, 1_400 * US);
            sim.run(1_500);
            assert_eq!(sim.pacer.reserve().reserve_ns(), Some(-signed_us(250)));
            sim.gpu.push((1_500, 200 * US));
            sim.run(30);
            // From here a GPU end after its target is late.
            sim.deadline = sim.period;
            sim.run(720);
            let last = *sim.starts.last().expect("a frame");
            assert_eq!(
                (last.reserve_ns, last.lead_held, last.margin_ns),
                (signed_us(500), true, Some(-signed_us(250))),
                "called at the minimum"
            );
            let late = sim.starts.len();
            sim.gpu.push((late, 650 * US));
            sim.gpu.push((late + 1, 200 * US));
            let readings = sim.readings.len();
            sim.run(1);
            if away {
                sim.pacer.set_path(PacePath {
                    full_screen: true,
                    ..PacePath::WINDOWED
                });
                sim.pacer.set_path(PacePath::WINDOWED);
            }
            sim.run(20);
            assert!(gpu_late(&sim, late, late + 1) == [late], "it ends late");
            let misses = sim.readings[readings..]
                .iter()
                .filter(|reading| reading.landing == Landing::ReserveMiss)
                .count();
            (misses, sim.pacer.reserve().reserve_ns())
        };
        assert_eq!(held_miss(false), (1, Some(-signed_us(150))), "E's miss");
        assert_eq!(held_miss(true).1, Some(-signed_us(250)), "held away");
    }

    /// A GPU event (three frames of 9 ms) is the GPU's: the judge reads
    /// each frame's G-time far past its prediction, E does not move, and
    /// the floor does not rise, even with the floor-rise rule set to one
    /// reading (at three, the first late reading drains and the frames
    /// behind it are not judged, so the rule would never see the event).
    #[test]
    fn a_gpu_event_moves_no_e_and_no_floor() {
        let mut sim = Sim::gpu_end(PANEL, 1, -signed_us(300), MS, 1_400 * US);
        sim.run(1_500);
        let before = sim.pacer.reserve().report().entries[0]
            .expect("the panel's entry")
            .counts();
        sim.gpu.push((1_500, 9 * MS));
        sim.gpu.push((1_503, 1_400 * US));
        let rises = sim.pacer.counts().floor_rises;
        sim.pacer.rise_readings = 1;
        sim.run(200);
        let after = sim.pacer.reserve().report().entries[0]
            .expect("the panel's entry")
            .counts();
        assert!(after.gpu_misses > before.gpu_misses, "{after:?}");
        assert_eq!(after.steps_up, before.steps_up);
        assert_eq!(sim.pacer.reserve().reserve_ns(), Some(-signed_us(250)));
        assert_eq!(sim.pacer.counts().floor_rises, rises);
        assert!(
            sim.readings.iter().any(
                |reading| reading.landing == Landing::GpuMiss && reading.gpu_ns == Some(9 * MS)
            )
        );
    }

    /// F-245: the one-sided plan's g_ref is the median of the first 256
    /// predictions, as the offline proof took it, not the median G-time.
    /// G-times of 1.0, then 1.5, then 2.0 ms give predictions whose median
    /// (1.5 ms) is none of the first, the last, the largest or the 0.9
    /// quantile. A clear starts it over, and the next 256 predictions set
    /// it again.
    #[test]
    fn g_ref_is_the_median_of_the_first_256_predictions() {
        let mut pacer = Pacer::new();
        let gpu = |id: u64| match id {
            0..107 => MS,
            107..200 => 1_500 * US,
            _ => 2 * MS,
        };
        let feed = |pacer: &mut Pacer, from: u64| {
            let mut predictions = Vec::new();
            // The 8th G-time gives the first prediction, the 263rd the
            // 256th.
            for id in from..from + 262 {
                pacer.on_gpu_time(id, gpu(id - from));
                predictions.extend(pacer.gpu_prediction());
                assert_eq!(pacer.gpu_ref, None, "{} predictions", predictions.len());
            }
            pacer.on_gpu_time(from + 262, gpu(262));
            predictions.extend(pacer.gpu_prediction());
            predictions
        };
        let mut predictions = feed(&mut pacer, 0);
        assert_eq!(predictions.len(), 256);
        let (first, last) = (predictions[0], predictions[255]);
        predictions.sort_unstable();
        let median = predictions[128];
        assert_eq!(median, 1_500 * US);
        assert!(median != first && median != last && median != predictions[255]);
        assert!(median != predictions[230], "the 0.9 quantile");
        assert_eq!(pacer.gpu_ref, Some(median));
        assert_eq!(pacer.gpu.median_ns(), Some(2 * MS), "not the median G-time");
        pacer.clear_gpu();
        assert_eq!((pacer.gpu_ref, pacer.gpu_ref_len), (None, 0));
        let from = pacer.gpu_from_id;
        assert_eq!(feed(&mut pacer, from).len(), 256);
        assert_eq!(pacer.gpu_ref, Some(median), "set again after the clear");
    }

    /// The fallback, m' = m + max(0, g_hat − g_ref): g_ref is the median
    /// of the first 256 predictions; a GPU step up raises the call lead by
    /// the step, and a step down never takes it below m.
    #[test]
    fn the_one_sided_plan_never_calls_later_than_m() {
        let mut sim = Sim::gpu_end(PANEL, 1, -signed_us(500), MS, 1_400 * US);
        sim.pacer.set_plan(PacePlan::OneSided);
        sim.pacer.set_fixed_lead(Some(signed_us(1_000)));
        sim.gpu.push((300, 1_800 * US));
        sim.gpu.push((400, 1_000 * US));
        sim.run(500);
        let leads = |from: usize, to: usize| -> Vec<i64> {
            sim.starts[from..to]
                .iter()
                .map(|start| start.reserve_ns)
                .collect()
        };
        assert!(leads(0, 300).iter().all(|&lead| lead == signed_us(1_000)));
        assert!(leads(310, 400).iter().all(|&lead| lead == signed_us(1_400)));
        assert!(leads(420, 500).iter().all(|&lead| lead == signed_us(1_000)));
    }

    #[test]
    fn presented_grid_sorted_window_median_matches_full_sort_across_unsorted_duplicates() {
        let nominal = 8_333_333_u64;
        let mut grid = PresentedGrid::new(nominal);
        let mut ring = Vec::new();
        let mut t = 1_000_000_000_u64;
        grid.observe(t);

        let mut x: u64 = 0x517c_c1b7_2722_0a95;
        for step in 0..160_usize {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            // Vary gaps within ±8% of nominal (well inside the 20% acceptance band),
            // including duplicate values and alternating high/low swings across > 64 samples.
            let jitter_i = match step % 6 {
                0 => 0_i64,
                1 => 250_000,
                2 => -250_000,
                _ => ((x >> 48) as i64 % 500_000) - 250_000,
            };
            let gap = (nominal as i64 + jitter_i) as u64;
            t += gap;
            grid.observe(t);
            if ring.len() < GRID_SAMPLES {
                ring.push(gap);
            } else {
                ring[step % GRID_SAMPLES] = gap;
            }
            let mut sorted = ring.clone();
            sorted.sort_unstable();
            assert_eq!(
                grid.period_ns(),
                sorted[sorted.len() / 2],
                "step {step} (len {})",
                ring.len()
            );
        }
    }

    /// Each started frame's glass less its target.
    fn offsets(starts: &[PaceStart]) -> Vec<u64> {
        starts
            .iter()
            .map(|start| start.glass_ns - start.target_ns)
            .collect()
    }

    /// Rule 8's slew from frame `from` on: each frame's glass advances by
    /// its target's advance within ⌈advance / 8⌉, and never goes back.
    fn assert_slewed(starts: &[PaceStart], from: usize) {
        for (i, pair) in starts[from..].windows(2).enumerate() {
            let advance = pair[1].target_ns - pair[0].target_ns;
            let step = pair[1]
                .glass_ns
                .checked_sub(pair[0].glass_ns)
                .expect("the glass never goes back");
            assert!(
                step.abs_diff(advance) <= advance.div_ceil(GLASS_SLEW_DIV),
                "frame {}: the glass moved {step} for a target's {advance}",
                from + i + 1
            );
        }
    }

    /// F-449 (rule 8). The DELL's frames land a refresh after their
    /// targets. Before the first reading the glass is the target (no floor,
    /// the offset a new window has: 0); the first floor is followed in 8
    /// frames a refresh of advance, within the slew; then every frame at the
    /// floor is sampled at the instant it reaches the glass.
    #[test]
    fn the_glass_starts_at_the_target_and_slews_onto_the_frames_glass() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        let offsets = offsets(&sim.starts);
        assert_eq!(offsets[0], 0, "no floor yet");
        assert_slewed(&sim.starts, 0);
        let first = offsets.iter().position(|&o| o > 0).expect("a floor read");
        let reached = offsets.iter().position(|&o| o == t).expect("the floor's");
        assert!(
            reached - first <= 8,
            "offset T {} frames on ({offsets:?})",
            reached - first
        );
        assert!(offsets[reached..].iter().all(|&o| o == t), "{offsets:?}");
        let depths = sim.depths(0);
        for (id, start) in sim.starts.iter().enumerate().skip(reached) {
            if depths[id] == 1 {
                assert_eq!(Some(start.glass_ns), sim.frame_glass[id], "frame {id}");
            }
        }
        assert!(depths[reached..].iter().filter(|&&d| d == 1).count() > 150);
    }

    /// A floor change slews the glass, both ways: the DELL's path goes a
    /// refresh deeper, its floor rises to 2 and the offset follows to 2T,
    /// then the path comes back (before the ladder's second probe, which
    /// finds it), the floor falls to 1 and the offset follows down, each
    /// frame within the slew.
    #[test]
    fn a_floor_change_slews_the_glass_up_and_down() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        let from = sim.starts.len() - 1;
        sim.deadline += t;
        sim.run(100);
        assert_eq!(sim.pacer.floor(), Some(2));
        assert_eq!(offsets(&sim.starts).last(), Some(&(2 * t)));
        sim.deadline -= t;
        sim.run(300);
        assert_eq!(sim.pacer.floor(), Some(1));
        let offsets = offsets(&sim.starts);
        assert_eq!(offsets.last(), Some(&t));
        assert!(
            offsets[from..].iter().any(|&o| o > t && o < 2 * t),
            "slewed"
        );
        assert_slewed(&sim.starts, from);
    }

    /// F-762 (b): rule 8's fall, pinned. The DELL's path goes a refresh
    /// deeper and the floor follows to 2; then it comes back, and a probe's
    /// frame drains the refresh of queue the floor counted: its target two
    /// refreshes on, its glass one, so the content steps two refreshes over
    /// one. The frames started before its reading carry the old offset and
    /// reach the glass a refresh before their stamps; the ramp down keeps
    /// the next [`GLASS_SLEW_DIV`] − 1 early by ⌈T/8⌉ less each; then every
    /// stamp is the frame's glass. (A rule-7 move that drains does the
    /// same; the Sim's holds make the frame ahead miss, so its moves follow
    /// a miss.)
    #[test]
    fn a_fall_stamps_the_frames_in_flight_and_the_ramp_early() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deadline += t;
        sim.run(100);
        assert_eq!(sim.pacer.floor(), Some(2));
        let from = sim.starts.len();
        sim.deadline -= t;
        sim.run(300);
        assert_eq!(sim.pacer.floor(), Some(1));
        let glass = |id: usize| sim.frame_glass[id].expect("on the glass");
        // How far each frame's stamp is before its glass.
        let early: Vec<i64> = (from..sim.starts.len())
            .map(|id| sim.starts[id].glass_ns.cast_signed() - glass(id).cast_signed())
            .collect();
        let first = early.iter().position(|&early| early != 0).expect("a fall");
        let drain = from + first;
        let refreshes = |ns: u64| (ns + t / 2) / t;
        let (now, before) = (sim.starts[drain], sim.starts[drain - 1]);
        assert_eq!(refreshes(now.target_ns - before.target_ns), 2, "the drain");
        assert_eq!(refreshes(glass(drain) - glass(drain - 1)), 1, "one refresh");
        assert_eq!(refreshes(now.glass_ns - before.glass_ns), 2, "the step");
        let run: Vec<i64> = early[first..]
            .iter()
            .copied()
            .take_while(|&early| early != 0)
            .collect();
        let in_flight = (drain..sim.starts.len())
            .take_while(|&id| sim.floors[id] == Some(2))
            .count();
        let (t, slew) = (t.cast_signed(), t.div_ceil(GLASS_SLEW_DIV).cast_signed());
        assert!(in_flight >= 1, "{run:?}");
        assert!(run[..in_flight].iter().all(|&early| early == t), "{run:?}");
        assert_eq!(
            run.len() - in_flight,
            GLASS_SLEW_DIV as usize - 1,
            "{run:?}"
        );
        for pair in run[in_flight - 1..].windows(2) {
            assert_eq!(pair[0] - pair[1], slew, "{run:?}");
        }
        assert!(
            early[first + run.len()..].iter().all(|&early| early == 0),
            "{early:?}"
        );
    }

    /// A frame after idle takes the floor's offset at once: nothing was
    /// sampled for longer than the change. The frames of a stream move by
    /// the slew.
    #[test]
    fn after_idle_the_glass_takes_the_floors_offset_at_once() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        // As if the floor had just been read at 1: the offset still 0.
        let target = sim.pacer.glass.target_ns.expect("a frame");
        sim.pacer.glass.offset_ns = 0;
        sim.pacer.glass.glass_ns = target;
        sim.run(1);
        let start = *sim.starts.last().expect("a frame");
        let advance = start.target_ns - target;
        assert_eq!(
            start.glass_ns - start.target_ns,
            advance.div_ceil(GLASS_SLEW_DIV)
        );
        sim.pacer.glass.offset_ns = 0;
        let (_, start) = sim.after_idle(250 * MS);
        assert_eq!(start.glass_ns - start.target_ns, t, "at once");
    }

    /// Rule 7 moves the glass with the target, and the clock with it: a
    /// frame moved mid-slew steps its successor's glass by its target's
    /// advance from the moved target, within the slew. Left on the unmoved
    /// target, the successor's advance would count the move (2T, a step of
    /// up to T/4 more than its target's).
    #[test]
    fn a_moved_frame_moves_the_glass_and_the_slew_counts_from_it() {
        let t = PANEL.period_ns;
        let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS).with_drawables(1_100 * US);
        sim.run(300);
        assert_eq!(offsets(&sim.starts).last(), Some(&(2 * t)));
        // Mid-slew: as if the floor had just been read at 2.
        let target = sim.pacer.glass.target_ns.expect("a frame");
        sim.pacer.glass.offset_ns = 0;
        sim.pacer.glass.glass_ns = target;
        let held = sim.starts.len();
        sim.holds.push_back((sim.pacer.counts().skips, 1));
        sim.run(20);
        assert_eq!(sim.moved, [held + 1], "the frame after the miss moved");
        let offsets = offsets(&sim.starts);
        assert!(offsets[held + 1] < 2 * t, "moved mid-slew: {offsets:?}");
        assert!(offsets[held + 1] > offsets[held], "{offsets:?}");
        assert_slewed(&sim.starts, held);
    }

    /// The glass clock's solve: a first frame and a frame after idle take
    /// the floor's offset; a frame with no floor holds the offset; a stream
    /// moves it by ⌈advance / 8⌉ either way; a target before the newest
    /// one's advances nothing, and the glass stands until the targets pass
    /// it. (The pacer plans no such target: the next frame starts after the
    /// last present call, a new grid's too. The `max` is a guard.)
    #[test]
    fn the_glass_clock_slews_holds_and_never_goes_back() {
        let t = PANEL.period_ns;
        let first = GlassClock::new().solve(BASE, false, Some(2), t);
        assert_eq!((first.offset_ns, first.glass_ns), (2 * t, BASE + 2 * t));
        let held = first.solve(BASE + t, false, None, t);
        assert_eq!(held.offset_ns, 2 * t, "no floor: held");
        let down = held.solve(BASE + 2 * t, false, Some(1), t);
        assert_eq!(down.offset_ns, 2 * t - t.div_ceil(GLASS_SLEW_DIV));
        let skip = down.solve(BASE + 4 * t, false, Some(1), t);
        assert_eq!(
            skip.offset_ns,
            down.offset_ns - (2 * t).div_ceil(GLASS_SLEW_DIV)
        );
        let idle = skip.solve(BASE + 100 * t, true, Some(3), t);
        assert_eq!(idle.offset_ns, 3 * t, "after idle: at once");
        // A new grid's first target, before the newest frame's glass.
        let back = idle.solve(BASE + 99 * t, false, None, t);
        assert_eq!(back.offset_ns, 3 * t, "no advance: the offset stands");
        assert_eq!(back.glass_ns, idle.glass_ns, "the glass stands");
        let on = back.solve(BASE + 101 * t, false, None, t);
        assert_eq!(on.glass_ns, BASE + 104 * t, "the targets passed it");
        let mut moved = on;
        moved.moved(2 * t);
        assert_eq!(moved.target_ns, Some(BASE + 103 * t));
        assert_eq!(moved.glass_ns, BASE + 106 * t);
        // A standing frame moved: solved again from its moved target, it
        // stands on where that is still before the glass.
        let mut stood = back;
        stood.moved(t);
        assert_eq!(stood.target_ns, Some(BASE + 100 * t));
        assert_eq!(stood.glass_ns, idle.glass_ns, "still standing");
        stood.moved(2 * t);
        assert_eq!(stood.glass_ns, BASE + 105 * t, "past it: on the offset");
    }

    /// A frame that made no present call (a clean build, no drawable) keeps
    /// the glass clock it started on: the next frame samples on from it,
    /// at the same offset.
    #[test]
    fn an_abandoned_frame_keeps_the_glass_clock() {
        let mut sim = dell(600 * US);
        sim.run(200);
        let mut decides = 0;
        let abandoned = loop {
            decides += 1;
            assert!(
                decides <= DECIDE_BUDGET,
                "no frame started in {DECIDE_BUDGET} decides, at {}",
                sim.now
            );
            match sim.pacer.decide(sim.now, WORK) {
                PaceDecision::Start(start) => break start,
                PaceDecision::WaitUntil(at) => sim.deliver(at),
                other => panic!("{other:?}"),
            }
        };
        sim.pacer.abandon();
        let from = sim.starts.len();
        sim.run(10);
        let next = sim.starts[from];
        assert!(next.target_ns > abandoned.target_ns);
        assert_eq!(
            next.glass_ns - next.target_ns,
            abandoned.glass_ns - abandoned.target_ns
        );
        assert_slewed(&sim.starts, from);
    }

    /// The Sim on `display`'s grid after [`Pacer::follow`], its frames
    /// `depth` refreshes deep.
    fn sim_onto(sim: &mut Sim, display: PaceDisplay, depth: u64) {
        sim.pacer.follow(display);
        sim.period = display.period_ns;
        sim.depth = depth;
        sim.deadline = add_signed(depth * display.period_ns, 250 * US as i64);
        sim.last_glass = None;
        sim.queue.clear();
    }

    /// [`Pacer::follow`] resets the floor and seeds the glass offset for
    /// the new grid (F-667); the target and the glass are kept, and the
    /// glass never goes back. From the panel (floor 2) onto the DELL, not
    /// seen before, one of the DELL's refreshes: its depth. Back on the
    /// panel, the two it last read there; on the DELL again, its one. A
    /// seed at the display's depth needs no slew, and each frame a refresh
    /// deep reaches the glass at its estimate. Onto the LG two deep, not
    /// seen, the seed (one LG refresh) errs low and slews up once the floor
    /// is read. A seed below the held offset leaves the first frames' glass
    /// standing at the last one's (it never goes back) until their targets
    /// pass it: at most the frames that cover the drop.
    #[test]
    fn a_new_display_seeds_the_glass_clock() {
        let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS);
        sim.run(300);
        assert_eq!(sim.pacer.glass.offset_ns, 2 * PANEL.period_ns);
        for (name, display, depth, seed, exact) in [
            ("onto the DELL", DELL, 1, DELL.period_ns, true),
            ("back on the panel", PANEL, 2, 2 * PANEL.period_ns, true),
            ("on the DELL again", DELL, 1, DELL.period_ns, true),
            ("onto the LG, two deep", LG, 2, LG.period_ns, false),
        ] {
            let clock = sim.pacer.glass;
            sim_onto(&mut sim, display, depth);
            assert_eq!(sim.pacer.glass.offset_ns, seed, "{name}: seeded");
            assert_eq!(
                (sim.pacer.glass.target_ns, sim.pacer.glass.glass_ns),
                (clock.target_ns, clock.glass_ns),
                "{name}: kept"
            );
            assert_eq!(sim.pacer.floor(), None, "{name}");
            let from = sim.starts.len();
            sim.run(300);
            let first = sim.starts[from];
            assert!(first.target_ns > clock.target_ns.expect("a frame"));
            assert_eq!(
                first.glass_ns,
                (first.target_ns + seed).max(clock.glass_ns),
                "{name}: held"
            );
            // Standing at the last glass while the seed is below it: at
            // most the refreshes that cover the drop; then slewed.
            let stood = sim.starts[from..]
                .iter()
                .take_while(|start| start.glass_ns == clock.glass_ns)
                .count();
            let drop = clock.offset_ns.saturating_sub(seed);
            let most = drop.div_ceil(display.period_ns);
            assert!(stood as u64 <= most, "{name}: stood {stood} frames");
            assert_slewed(&sim.starts, from + stood);
            assert_eq!(sim.pacer.floor(), Some(depth as i64), "{name}");
            let floor_ns = depth * display.period_ns;
            let offsets = offsets(&sim.starts[from..]);
            let reached = offsets
                .iter()
                .position(|&offset| offset == floor_ns)
                .expect("the floor's offset");
            assert!(
                offsets[reached..].iter().all(|&offset| offset == floor_ns),
                "{name}: {offsets:?}"
            );
            // From a seed at the depth every frame is on its floor's glass,
            // or stands at the last one's.
            let unslewed = sim.starts[from - 1..].windows(2).all(|pair| {
                pair[1].glass_ns == (pair[1].target_ns + floor_ns).max(pair[0].glass_ns)
            });
            assert_eq!(unslewed, exact, "{name}: no slew from a seed at the depth");
            // Once the grid has its phase (a floor read), each frame a
            // refresh deep reaches the glass at its estimate.
            let read = sim.floors[from..]
                .iter()
                .position(Option::is_some)
                .expect("a floor read");
            let depths = sim.depths(from);
            let checked = from + reached.max(read);
            for (id, start) in sim.starts.iter().enumerate().skip(checked) {
                if depths[id - from] == depth {
                    assert_eq!(
                        Some(start.glass_ns),
                        sim.frame_glass[id],
                        "{name}: frame {id}"
                    );
                }
            }
        }
    }

    /// Each seed [`Pacer::follow`] gives (F-667), from a window on the
    /// panel whose floor and base read 2: a new rate on the same display
    /// takes that floor, no deeper than the base, on its period, and with no
    /// floor read since, the held offset's whole refreshes (rounded down);
    /// a display not seen before takes one of its refreshes, whatever is
    /// held; one seen before, the depth it last read there, at the rate it
    /// read it (at another, one refresh). Onto the slots 0, and after them
    /// 0, never a learned depth. A display is learned no deeper than its
    /// base, and not at all before the startup probes settle a base and the
    /// confirmation probe checks it, or while a path change waits for its
    /// first reading. One move told in two follows (a rate, then a display,
    /// or the other way) seeds at most a refresh either way. No seed reads
    /// a floor.
    #[test]
    fn follow_seeds_each_change_from_what_it_knows() {
        let t = PANEL.period_ns;
        let hz_60 = PaceDisplay {
            period_ns: 16_666_667,
            ..PANEL
        };
        let fresh = || {
            let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS);
            sim.run(300);
            assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
            sim
        };
        let mut seeds = Vec::new();
        let mut follow = |sim: &mut Sim, display: PaceDisplay| {
            sim.pacer.follow(display);
            assert_eq!(sim.pacer.floor(), None);
            seeds.push(sim.pacer.glass.offset_ns);
        };
        // The floor on 60 Hz; then, no floor read, the held two of them.
        let mut sim = fresh();
        follow(&mut sim, hz_60);
        follow(&mut sim, PANEL);
        // Mid-slew, the held offset rounds down to a refresh.
        sim.pacer.glass.offset_ns = 3 * t / 2;
        follow(&mut sim, hz_60);
        // Not seen: one of the LG's refreshes, from a held offset above it
        // (two of the panel's) or below it.
        follow(&mut fresh(), LG);
        let mut sim = fresh();
        sim.pacer.glass.offset_ns = MS;
        follow(&mut sim, LG);
        // The panel, left with its floor of 2: learned, whatever is held.
        let mut sim = fresh();
        follow(&mut sim, DELL);
        sim.pacer.glass.offset_ns = 0;
        follow(&mut sim, PANEL);
        // Onto the slots (another display): 0, and back on the panel still
        // 0, its learned two not taken.
        let slots = PaceDisplay {
            id: 9,
            period_ns: 0,
            ..PANEL
        };
        follow(&mut sim, slots);
        follow(&mut sim, PANEL);
        // Learned no deeper than the base; not learned with no base, with
        // the confirmation probe still due, or with a path change waiting
        // for its first reading (the panel back from the DELL then seeds
        // 0: no floor read, the held 0 is its depth).
        for (base, confirm, left) in [
            (Some(1), false, false),
            (None, false, false),
            (Some(2), true, false),
            (Some(2), false, true),
        ] {
            let mut sim = fresh();
            sim.pacer.base = base;
            sim.pacer.confirm_at = confirm.then_some(sim.now);
            sim.pacer.floor_left = left;
            follow(&mut sim, DELL);
            sim.pacer.glass.offset_ns = 0;
            follow(&mut sim, PANEL);
        }
        // One move told in two follows, either order: the rate first (the
        // floor on the LG's period, then onto the LG not seen: capped at a
        // refresh), or the display first (capped at once, then its held
        // refresh on the same display).
        let lg_rate = PaceDisplay {
            period_ns: LG.period_ns,
            ..PANEL
        };
        let mut sim = fresh();
        follow(&mut sim, lg_rate);
        follow(&mut sim, LG);
        let mut sim = fresh();
        follow(
            &mut sim,
            PaceDisplay {
                kind: PANEL.kind,
                ..LG
            },
        );
        follow(&mut sim, LG);
        let dell = DELL.period_ns;
        assert_eq!(
            seeds,
            [
                2 * hz_60.period_ns,
                2 * t,
                hz_60.period_ns,
                LG.period_ns,
                LG.period_ns,
                dell,
                2 * t,
                0,
                0,
                dell,
                t,
                dell,
                0,
                dell,
                0,
                dell,
                0,
                2 * LG.period_ns,
                LG.period_ns,
                LG.period_ns,
                LG.period_ns,
            ]
        );
    }

    /// [`Pacer::follow`]'s seed (F-667) on the same display, by the base,
    /// the rate and the slots, from a window on the panel whose floor and
    /// base read 2: a move back onto a learned display told display first
    /// takes its depth at the rate's follow; a floor read wins over a depth
    /// learned at the new rate; after the slots no learned depth is taken;
    /// a floor above the base counts as the base on a new rate; a depth
    /// learned at one rate is not taken at another.
    #[test]
    fn follow_seeds_by_the_base_the_rate_and_the_slots() {
        let t = PANEL.period_ns;
        let hz_60 = PaceDisplay {
            period_ns: 16_666_667,
            ..PANEL
        };
        let slots = PaceDisplay {
            id: 9,
            period_ns: 0,
            ..PANEL
        };
        let fresh = || {
            let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS);
            sim.run(300);
            assert_eq!((sim.pacer.floor(), sim.pacer.base), (Some(2), Some(2)));
            sim
        };
        let mut seeds = Vec::new();
        let mut follow = |sim: &mut Sim, display: PaceDisplay| {
            sim.pacer.follow(display);
            assert_eq!(sim.pacer.floor(), None);
            seeds.push(sim.pacer.glass.offset_ns);
        };
        // Back onto the learned panel, told display first (at the DELL's
        // rate: not learned there, one refresh), then its rate: the two it
        // learned at 120 Hz.
        let mut sim = fresh();
        follow(&mut sim, DELL);
        follow(
            &mut sim,
            PaceDisplay {
                period_ns: DELL.period_ns,
                ..PANEL
            },
        );
        follow(&mut sim, PANEL);
        // A floor read wins over a depth learned at the new rate (an older
        // slot, kept: nothing is learned before the confirmation probe).
        let mut sim = fresh();
        sim.pacer.confirm_at = Some(sim.now);
        let key = sim.pacer.depth_key(hz_60);
        sim.pacer.reserve.learn_depth(key, hz_60.period_ns, 1);
        follow(&mut sim, hz_60);
        // After the slots, the panel's learned depth is not taken on a rate
        // change either: the offset stays 0.
        let mut sim = fresh();
        follow(&mut sim, slots);
        follow(&mut sim, hz_60);
        follow(&mut sim, PANEL);
        // A floor above the base (a queue's, or a transient's) counts as
        // the base on a new rate.
        let mut sim = fresh();
        sim.pacer.base = Some(1);
        follow(&mut sim, hz_60);
        // The panel learned at 120 Hz, back at 60 Hz: not taken (one
        // refresh, from the DELL's held one), where its two would be.
        let mut sim = fresh();
        follow(&mut sim, DELL);
        follow(&mut sim, hz_60);
        let dell = DELL.period_ns;
        assert_eq!(
            seeds,
            [
                dell,
                dell,
                2 * t,
                2 * hz_60.period_ns,
                0,
                0,
                0,
                hz_60.period_ns,
                dell,
                hz_60.period_ns,
            ]
        );
    }

    /// The glass follows the floor as of each frame's start, not as of its
    /// plan: a reading that arrives while a planned frame waits for its
    /// start is followed by that frame. Every start moves the offset toward
    /// the floor the pacer holds as it starts, on each display (each with
    /// readings arriving in a plan's wait; a floor read at the plan was
    /// followed a frame late on all three).
    #[test]
    fn the_glass_follows_a_floor_read_in_its_plans_wait() {
        let cases = [
            ("DELL", DELL, 1, 200 * US),
            ("panel", PANEL, 2, 600 * US),
            ("LG", LG, 1, MS),
        ];
        for (name, display, depth, lag) in cases {
            let t = display.period_ns;
            let mut sim = Sim::new(display, depth, 250 * US as i64, lag);
            sim.run(150);
            let offsets = offsets(&sim.starts);
            let first = sim
                .floors
                .iter()
                .position(Option::is_some)
                .expect("a floor read");
            assert!(offsets[first] > 0, "{name}: the first floor's start");
            for (id, floor) in sim.floors.iter().enumerate().skip(1) {
                let Some(floor) = floor else { continue };
                let wanted = (*floor).max(0).unsigned_abs() * t;
                let (before, after) = (offsets[id - 1], offsets[id]);
                assert_eq!(
                    after.cmp(&before),
                    wanted.cmp(&before),
                    "{name}: frame {id}: {before} -> {after} toward {wanted}"
                );
            }
        }
    }

    /// Onto the slots (a display with no period) the offset goes to 0, as
    /// the slots sample at their targets; a paced display after them slews
    /// up from it, where the held offset would jump the samples the
    /// floor's refreshes ahead. The glass is kept: it never goes back.
    #[test]
    fn after_the_slots_the_glass_slews_up_from_zero() {
        let t = PANEL.period_ns;
        let mut sim = Sim::new(PANEL, 2, 250 * US as i64, MS);
        sim.run(300);
        let clock = sim.pacer.glass;
        assert_eq!(clock.offset_ns, 2 * t);
        let slots = PaceDisplay {
            period_ns: 0,
            ..PANEL
        };
        sim.pacer.follow(slots);
        assert_eq!(sim.pacer.decide(sim.now, WORK), PaceDecision::NoDisplay);
        assert_eq!(
            (sim.pacer.glass.offset_ns, sim.pacer.glass.glass_ns),
            (0, clock.glass_ns)
        );
        // Back on the panel after a second on the slots.
        sim.pacer.follow(PANEL);
        sim.last_glass = None;
        sim.queue.clear();
        sim.deliver(sim.now + 1_000 * MS);
        let from = sim.starts.len();
        sim.run(300);
        let first = sim.starts[from];
        assert_eq!(first.glass_ns, first.target_ns, "from offset 0");
        assert_slewed(&sim.starts, from);
        assert_eq!(offsets(&sim.starts[from..]).last(), Some(&(2 * t)));
    }

    /// The first target a frame deciding at the sim's clock can make, as a
    /// present deadline's solve finds it (from the clock less the start's
    /// tolerance), before any skip or check moves it.
    fn first_feasible(sim: &Sim) -> u64 {
        let tolerance = (WORK / 2).max(PACE_MAX_SPIN_NS);
        sim.pacer.plan_at_of(sim.now - tolerance, WORK).target_ns
    }

    /// F-446: the frame a registration's `PresentAt(at)` wants, as all the
    /// demand: run until it starts (each wait checked by [`Sim::run`]).
    fn present_frame(sim: &mut Sim, at: u64) -> PaceStart {
        sim.present = Some(at);
        sim.run(1);
        sim.present = None;
        *sim.starts.last().expect("a frame started")
    }

    /// The first target from `first` on whose glass reaches `at`, by a
    /// linear scan: [`Pacer::present_target`]'s reference. Before the
    /// grid has a phase, the targets are those a period apart through
    /// the deadline's own (`at` less the offset wanted), when that is at or
    /// after `first`; else they start at `first`.
    fn scanned(pacer: &Pacer, first: u64, at: u64) -> u64 {
        let floor = pacer.window.floor();
        let t = pacer.grid.period_ns();
        let mut target = first;
        let own = at.saturating_sub(pacer.glass.wanted(floor, t));
        if !pacer.grid.anchored() && own >= first {
            let phase = own % t;
            target = phase + first.saturating_sub(phase).div_ceil(t) * t;
        }
        while pacer.glass_on(target, floor) < at {
            target += t;
        }
        target
    }

    /// F-446: the present solve's target is the first from the first
    /// feasible one on whose glass reaches the deadline, as a linear scan
    /// finds it: in a steady stream on each display, mid-slew from below
    /// and above the floor's offset (from above, the glass goes back
    /// across the after-idle edge), on a new display's grid and before any
    /// frame; from first targets either side of the edge, for deadlines
    /// at each glass and between, from before the first target's glass to
    /// 30 refreshes on, and 10 000 on.
    #[test]
    fn the_present_target_is_the_first_whose_glass_reaches_the_deadline() {
        let mut states = Vec::new();
        for (display, depth, other) in [(DELL, 1, LG), (PANEL, 2, DELL), (LG, 1, PANEL)] {
            let t = display.period_ns;
            let mut sim = Sim::new(display, depth, 250 * US as i64, MS);
            sim.run(200);
            let target = sim.pacer.glass.target_ns.expect("a frame");
            states.push(sim.pacer.clone());
            for offset in [0, 3 * t, 5 * t / 2] {
                let mut pacer = sim.pacer.clone();
                pacer.glass.offset_ns = offset;
                pacer.glass.glass_ns = target + offset;
                states.push(pacer);
            }
            let mut moved = sim.pacer.clone();
            moved.follow(other);
            states.push(moved);
        }
        let mut fresh = call_pacer();
        fresh.follow(DELL);
        states.push(fresh);
        let mut checked = 0;
        for (state, pacer) in states.iter().enumerate() {
            let t = pacer.grid.period_ns();
            let floor = pacer.window.floor();
            let last = pacer.last_target_ns.unwrap_or(BASE);
            for k in 1..=8 {
                let first = last + k * t;
                let glass: Vec<u64> = (0..32)
                    .map(|n| pacer.glass_on(first + n * t, floor))
                    .collect();
                let from = glass[0].saturating_sub(2 * t);
                let between = (0..32 * 7).map(|n| from + n * t / 7 + 13);
                // And a deadline a minute or more on.
                let far = from + 10_000 * t + 13;
                for at in glass.iter().copied().chain(between).chain([far]) {
                    assert_eq!(
                        pacer.present_target(first, at, pacer.idle_edge()),
                        scanned(pacer, first, at),
                        "state {state}: first {k}, at {at}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 30_000, "{checked}");
    }

    /// F-446 on each display: a present deadline 0.3 T or 0.7 T into a
    /// refresh, near (from inside the stream's queue to 20 refreshes on)
    /// or after a rest, starts the first frame whose glass is at or after
    /// it: the frame lands there, within a refresh of the deadline, the
    /// target before it would not reach the deadline, and its present call
    /// is made m before its target, as every frame's: no latency is added.
    #[test]
    fn a_present_deadline_starts_the_first_frame_on_the_glass_at_or_after_it() {
        for (name, display, depth) in [("DELL", DELL, 1), ("panel", PANEL, 2), ("LG", LG, 1)] {
            let t = display.period_ns;
            for rest in [false, true] {
                for tenths in [3, 7] {
                    for ahead in [0, 1, 2, 3, 20] {
                        let case = format!("{name} rest {rest} {tenths}/10 ahead {ahead}");
                        let mut sim = Sim::new(display, depth, 250 * US as i64, MS);
                        sim.run(200);
                        // Settled, within a bound (F-508 council T-F5).
                        for _ in 0..64 {
                            if sim.pacer.skip_due == 0 && sim.pacer.check.is_none() {
                                break;
                            }
                            sim.run(1);
                        }
                        assert!(
                            sim.pacer.skip_due == 0 && sim.pacer.check.is_none(),
                            "{case}: the skip and check settle"
                        );
                        let last = *sim.starts.last().expect("a frame");
                        assert_eq!(last.glass_ns - last.target_ns, depth * t, "{case}");
                        if rest {
                            sim.deliver(sim.now + 250 * MS);
                        }
                        // The newest glass, or after a rest the first refresh
                        // on its grid a frame started now could reach.
                        let refresh = if rest {
                            last.glass_ns + (sim.now + 3 * t - last.glass_ns).div_ceil(t) * t
                        } else {
                            last.glass_ns
                        };
                        let at = refresh + ahead * t + tenths * t / 10;
                        let waits = sim.present_waits;
                        let start = present_frame(&mut sim, at);
                        assert!(sim.present_waits - waits <= 1, "{case}: woken to its start");
                        let id = sim.starts.len() - 1;
                        let before = sim.present_before.as_ref().expect("its pacer");
                        assert!(start.glass_ns >= at, "{case}");
                        assert!(start.glass_ns - at < t, "{case}");
                        assert!(
                            before.glass_on(start.target_ns - t, before.floor()) < at,
                            "{case}: the target before reaches it"
                        );
                        assert_eq!(sim.frame_glass[id], Some(start.glass_ns), "{case}");
                        assert_eq!(
                            start.target_ns - start.call_ns,
                            last.target_ns - last.call_ns,
                            "{case}: m"
                        );
                        assert!(sim.late_calls(id).is_empty(), "{case}");
                    }
                }
            }
        }
    }

    /// F-841: every 16th frame of a steady GPU-end stream waits for the
    /// GPU to wake, 0.9 ms (a presenting window's late start). Told so, the
    /// pacer leads each
    /// at the unwarmed frames' G-time: the prior's, then their own (about
    /// 1.2 ms). Its excess over the warmed lead is past the start's
    /// tolerance, so each is planned again for the next refresh, led so: a
    /// refresh later on the glass, and no GPU miss. The warmed prediction
    /// does not move, and the unwarmed frames' own ring learns their
    /// G-time. The positive control: not told (`blind`), the same frames
    /// land as GPU misses and none is planned again.
    #[test]
    fn an_unwarmed_frame_is_led_at_the_unwarmed_g_time_and_lands_no_gpu_miss() {
        const fn every_16th(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(16)
        }
        for blind in [false, true] {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            sim.unwarmed_of = Some(every_16th);
            // The told plan itself: the gate never trips (F-856).
            sim.pacer.prewarm_gate_open = true;
            sim.late_start = 900 * US;
            sim.blind = blind;
            sim.run(2_000);
            let before = (sim.pacer.counts(), dell_entry(&sim).counts());
            let (readings, frames) = (sim.readings.len(), sim.starts.len());
            let warm = sim.pacer.gpu_prediction().expect("a prediction");
            sim.run(1_600);
            let (counts, entry) = (sim.pacer.counts(), dell_entry(&sim).counts());
            let gpu_misses = sim.readings[readings..]
                .iter()
                .filter(|reading| reading.landing == Landing::GpuMiss)
                .count();
            // From the frame before the first unwarmed one.
            let repeats = sim.glass_repeats(frames - 1);
            let case = format!(
                "blind {blind}: {gpu_misses} GPU misses, {repeats} repeats, {counts:?}, {entry:?}"
            );
            println!("F-841 {case}");
            assert_eq!(sim.pacer.floor(), Some(1), "{case}");
            assert_eq!(sim.pacer.gpu_prediction(), Some(warm), "{case}");
            if blind {
                assert_eq!(counts.unwarmed_starts, 0, "{case}");
                assert!(gpu_misses >= 50, "{case}");
                continue;
            }
            assert_eq!(
                counts.unwarmed_starts - before.0.unwarmed_starts,
                100,
                "{case}"
            );
            assert_eq!(
                counts.unwarmed_replans - before.0.unwarmed_replans,
                100,
                "{case}"
            );
            assert_eq!(gpu_misses, 0, "{case}");
            assert_eq!(entry.gpu_misses, before.1.gpu_misses, "{case}");
            assert_eq!(repeats, 100, "{case}: one refresh each");
            let own = sim.pacer.unwarmed_prediction().expect("learned");
            assert_eq!(own.predicted_ns, 1_200 * US, "{case}");
            let excess = sim.pacer.gpu_unwarmed_predicted.map(|own| own.predicted_ns);
            assert_eq!(excess, Some(900 * US), "{case}: learned as the excess");
        }
    }

    /// F-841: an unwarmed frame is planned at the warmed prediction plus
    /// [`UNWARMED_GPU_PRIOR`] until [`crate::GPU_KNOWN_MIN`] unwarmed
    /// G-times are known, then at their own prediction (at least the
    /// warmed one), and so is the frame after it; the others keep the
    /// warmed prediction throughout. A late start of only 0.2 ms still
    /// plans each again: started on its target, its GPU would end 0.2 ms
    /// late and E keeps no such spare (it lands a reserve miss, steps E up
    /// and queues the next frames). Planned again, each lands on its
    /// refresh, and E takes no step up.
    #[test]
    fn an_unwarmed_frame_takes_the_prior_until_its_own_g_times_are_known() {
        const fn every_8th(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(8)
        }
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.unwarmed_of = Some(every_8th);
        // The told plan itself: the gate never trips (F-856).
        sim.pacer.prewarm_gate_open = true;
        sim.late_start = 200 * US;
        sim.run(2_000);
        let warm = sim.pacer.gpu_prediction().expect("a prediction");
        let entry = dell_entry(&sim).counts();
        let (readings, frames) = (sim.readings.len(), sim.starts.len());
        let before = sim.pacer.counts();
        sim.run(800);
        let counts = sim.pacer.counts();
        let planned: Vec<_> = (frames..sim.starts.len())
            .filter(|&id| every_8th(id as u64))
            .map(|id| sim.starts[id].gpu_predicted_ns)
            .collect();
        let prior = Some(warm + UNWARMED_GPU_PRIOR_NS);
        let case = format!("{planned:?}, {counts:?}");
        println!("F-841 {case}");
        assert_eq!(sim.pacer.floor(), Some(1), "{case}");
        assert_eq!(planned.len(), 100, "{case}");
        // The G-time of the eighth reaches the pacer at the ninth's submit
        // at the latest, so the ninth may still be planned on the prior.
        assert!(planned[..8].iter().all(|&gpu| gpu == prior), "{case}");
        assert!(
            planned[9..].iter().all(|&gpu| gpu == Some(500 * US)),
            "{case}"
        );
        assert!(
            (frames..sim.starts.len())
                .filter(|&id| id % 8 > 1)
                .all(|id| sim.starts[id].gpu_predicted_ns == Some(warm)),
            "{case}"
        );
        assert_eq!(
            counts.unwarmed_replans - before.unwarmed_replans,
            100,
            "{case}"
        );
        assert_eq!(sim.glass_repeats(frames - 1), 100, "{case}");
        assert!(
            sim.readings[readings..]
                .iter()
                .all(|reading| reading.late == 1 && reading.landing == Landing::Clean),
            "{case}"
        );
        let after = dell_entry(&sim).counts();
        assert_eq!(after.steps_up, entry.steps_up, "{case}");
        assert_eq!(after.reserve_misses, entry.reserve_misses, "{case}");
    }

    /// F-841: a run of 48 unwarmed frames is planned again once, at its
    /// first: each after it is led for an unwarmed frame from its plan, so
    /// its start is on time. One refresh repeats, no frame lands a GPU
    /// miss, the frame after the run is led as the run was, the next is led
    /// warm again, and the warmed prediction never moved. The positive
    /// control: with no lead after an unwarmed frame (`after_unwarmed`
    /// cleared before each decide), every one of the run is planned again.
    #[test]
    fn a_run_of_unwarmed_frames_is_planned_again_once() {
        const fn run(id: u64) -> bool {
            id >= 2_000 && id < 2_048
        }
        for control in [false, true] {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            sim.unwarmed_of = Some(run);
            // The told plan itself: the gate never trips (F-856).
            sim.pacer.prewarm_gate_open = true;
            sim.late_start = 900 * US;
            sim.run(2_000);
            let warm = sim.pacer.gpu_prediction();
            let (readings, frames) = (sim.readings.len(), sim.starts.len());
            let before = sim.pacer.counts();
            if control {
                while sim.frames < 2_400 {
                    sim.pacer.after_unwarmed = false;
                    sim.run(1);
                }
            } else {
                sim.run(400);
            }
            let counts = sim.pacer.counts();
            let replans = counts.unwarmed_replans - before.unwarmed_replans;
            let gpu_misses = sim.readings[readings..]
                .iter()
                .filter(|reading| reading.landing == Landing::GpuMiss)
                .count();
            let repeats = sim.glass_repeats(frames - 1);
            let case = format!(
                "control {control}: {replans} planned again, {repeats} repeats, \
                 {gpu_misses} GPU misses, {counts:?}"
            );
            println!("F-841 {case}");
            assert_eq!(gpu_misses, 0, "{case}");
            assert_eq!(sim.pacer.floor(), Some(1), "{case}");
            if control {
                assert_eq!(replans, 48, "{case}");
                continue;
            }
            assert_eq!(replans, 1, "{case}");
            assert_eq!(repeats, 1, "{case}");
            let own = sim.pacer.unwarmed_prediction().map(|own| own.predicted_ns);
            assert_eq!(own, Some(1_200 * US), "{case}");
            assert_eq!(sim.starts[2_048].gpu_predicted_ns, own, "{case}");
            assert_eq!(sim.starts[2_049].gpu_predicted_ns, warm, "{case}");
            assert_eq!(sim.pacer.gpu_prediction(), warm, "{case}");
        }
    }

    /// F-841: on the DELL's path model (a frame after an empty target lands
    /// a refresh shallower a quarter of the time, the next one half the time
    /// after a shallow one), every 16th frame unwarmed and the pacer told:
    /// each is planned again, a repeat every 16 frames, and the guard's run
    /// a repeat opens ([`REPEAT_GUARD_READINGS`]) keeps the floor at the
    /// path's 2 on every frame of 40 seeds x 3,200 (F-831's bar is 0.1 %),
    /// one glass repeat for each frame planned again. The positive control:
    /// the repeats unmarked (`Sim`'s `unmarked`: no guard on them), the
    /// floor drops below 2 on every seed. With the gate live (F-856) it
    /// trips, re-arms and trips again; the floor holds at 2 on all but a
    /// few frames (under F-831's bar over the 40 seeds). On writing, at the
    /// share rule: 0 of 128,000 (four in a minute, the rule before it: 12,
    /// all on one seed, 3 skips there). Printed with `--nocapture`.
    #[test]
    fn planned_unwarmed_repeats_keep_the_dells_floor() {
        // The gated arm's frames below 2, floor changes and frames.
        let mut gated_totals = (0, 0, 0);
        for (control, gated) in [(false, false), (true, false), (false, true)] {
            for seed in 1..=40_u64 {
                let mut sim = dell_path();
                sim.seed = 0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed);
                sim.run(1_000);
                assert_eq!(sim.pacer.floor(), Some(2), "seed {seed}");
                sim.unwarmed_of = Some(every_16th_from_1_000);
                // The told plan itself, but in the gated arm: the gate never
                // trips (F-856).
                sim.pacer.prewarm_gate_open = !gated;
                sim.late_start = 900 * US;
                sim.shallow = Some((250, 500));
                sim.unmarked = control;
                let before = sim.pacer.counts();
                let (frames, readings) = (sim.starts.len(), sim.readings.len());
                let mut below = 0;
                for _ in 0..3_200 {
                    sim.run(1);
                    below += u64::from(sim.pacer.floor().unwrap_or(i64::MAX) < 2);
                }
                let counts = sim.pacer.counts();
                let replans = counts.unwarmed_replans - before.unwarmed_replans;
                let repeats = sim.glass_repeats(frames - 1);
                let changes = counts.floor_changes - before.floor_changes;
                let gpu_misses = sim.readings[readings..]
                    .iter()
                    .filter(|reading| reading.landing == Landing::GpuMiss)
                    .count();
                let case = format!(
                    "control {control} gated {gated} seed {seed}: {below} frames below 2, \
                     {changes} floor changes, {replans} planned again, {repeats} repeats, \
                     {} offs, {gpu_misses} GPU misses, {} skips",
                    counts.prewarm_offs - before.prewarm_offs,
                    counts.skips - before.skips
                );
                println!("F-841 {case}");
                if control {
                    assert!(below > 0, "{case}");
                    continue;
                }
                if gated {
                    // It trips, re-arms and trips again.
                    assert!(counts.prewarm_offs >= before.prewarm_offs + 2, "{case}");
                    gated_totals.0 += below;
                    gated_totals.1 += changes;
                    gated_totals.2 += 3_200;
                    continue;
                }
                // Frames 1,008 to 4,192, every 16th: 200.
                assert_eq!(
                    (below, changes, replans, repeats),
                    (0, 0, 200, 200),
                    "{case}"
                );
            }
        }
        // Gated: under F-831's bar.
        println!("F-856 gated: {gated_totals:?}");
        assert!(gated_totals.0 * 1_000 < gated_totals.2, "{gated_totals:?}");
    }

    /// Every 16th frame from frame 1,000 on (F-841's DELL tests).
    const fn every_16th_from_1_000(id: u64) -> bool {
        id >= 1_000 && id.is_multiple_of(16)
    }

    /// F-841 through the DELL's misses: the 2026-12-08 window run's holds
    /// replayed as `the_dells_shallow_landings_keep_floor_2` replays them
    /// (64 seeds a hold, the shallow landings at (250, 500), from 5 s after
    /// the arrival), every 16th frame unwarmed and the pacer told. Skips now
    /// come about every 16 frames too, and a repeat's frame keeps its own
    /// guard run whatever a skip's mark does (a repeat that spends a skip,
    /// or comes after a mark another frame took, or is moved on its
    /// acquire), and a frame late for its target right after a repeat is
    /// guarded too. The floor stands at 1 for under 0.1 % of the readings
    /// (F-831's bar), as with no unwarmed frames. The positive control: the
    /// frames unmarked, over 1 %. On writing: none 79 of 301,479 readings
    /// (0.026 %), told 244 of 289,431 (0.084 %), unmarked 61,507 of 277,711
    /// (22.1 %); with the gate live (F-856), 79 of 300,856 (0.026 %).
    /// Before the frame right after a repeat was marked, 358 (0.124 %);
    /// before a repeat drained the queue, 2,664 (0.93 %); with the repeat's
    /// mark on its target (the first draft), 6,556 (2.3 %). Printed with
    /// `--nocapture`.
    #[test]
    fn planned_unwarmed_repeats_keep_the_dells_floor_through_its_misses() {
        let mut rates = Vec::new();
        let mut offs = Vec::new();
        for (name, unwarmed, unmarked) in [
            ("none", false, false),
            ("told", true, false),
            ("unmarked", true, true),
            ("gated", true, false),
        ] {
            let mut totals = MissTotals::default();
            for (hold, (_, refreshes, _, misses)) in (1_u64..).zip(dell_holds()) {
                for seed in 1..=64_u64 {
                    let mut sim = dell_path();
                    sim.shallow = Some((250, 500));
                    sim.seed ^= seed.wrapping_mul(0xD1B5_4A32_D192_ED03)
                        ^ hold.wrapping_mul(0xA24B_AED4_963E_E407);
                    sim.shallow_until = BASE + 20 * DELL.period_ns;
                    if unwarmed {
                        sim.unwarmed_of = Some(every_16th_from_1_000);
                        // The told plan itself, but in the gated arm: the
                        // gate never trips (F-856).
                        sim.pacer.prewarm_gate_open = name != "gated";
                        sim.late_start = 900 * US;
                        sim.unmarked = unmarked;
                    }
                    totals.add(&replay_misses(sim, 5_000 * MS, refreshes, &misses));
                }
            }
            println!("F-841 through misses, {name}: {totals:?}");
            rates.push((name, totals.floor_1_readings, totals.readings));
            offs.push(totals.prewarm_offs);
        }
        let [none, told, unmarked, gated] = rates[..] else {
            unreachable!()
        };
        // The gated arm's gate trips; the told arm's is held open.
        assert!(offs[3] > 0 && offs[1] == 0, "{offs:?}");
        assert!(none.1 * 1_000 < none.2, "{none:?}");
        assert!(told.1 * 1_000 < told.2, "{told:?}");
        assert!(unmarked.1 * 100 > unmarked.2, "{unmarked:?}");
        assert!(gated.1 * 1_000 < gated.2, "{gated:?}");
    }

    /// F-841: a frame planned again for an unwarmed lead leaves its first
    /// target empty, as a skip does, so its reading is the shallow guard's
    /// (rule 4): its lead is marked ([`Lead::unwarmed_gap`]), and a display that
    /// lands it a refresh shallow after the empty target does not drop the
    /// floor on it alone. It sets no skip's mark: the frames before it are
    /// judged as any.
    #[test]
    fn a_planned_unwarmed_repeat_arms_the_shallow_guard() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        assert_eq!(sim.pacer.judge_from, None, "nothing to guard yet");
        let PaceDecision::WaitUntil(start) = sim.pacer.decide(sim.now, WORK) else {
            panic!("a wait");
        };
        let decision = sim.pacer.decide_with(start, WORK, None, Warmth::Unwarmed);
        let PaceDecision::WaitUntil(moved) = decision else {
            panic!("planned again: {decision:?}");
        };
        let decision = sim.pacer.decide_with(moved, WORK, None, Warmth::Unwarmed);
        assert!(matches!(decision, PaceDecision::Start(_)), "{decision:?}");
        let pending = sim.pacer.pending.expect("started");
        assert!(pending.lead.unwarmed_gap);
        assert_eq!(sim.pacer.judge_from, None);
        assert_eq!(
            sim.pacer.moved,
            Some((pending.target_ns, 1)),
            "the target it left empty drains a late reading's queue"
        );
    }

    /// F-841: the frame right after a planned repeat, late for its own
    /// target (the repeat's longer lead or late call held it), follows a
    /// target left empty: marked ([`Lead::unwarmed_gap`]), its reading the
    /// shallow guard's. One on its own target is not, nor is a frame a warm
    /// stream leaves a target empty before (rule 4 reads it as it comes).
    #[test]
    fn a_frame_late_after_a_repeat_is_marked() {
        fn started_from(sim: &mut Sim, mut now: u64) -> Pending {
            loop {
                match sim.pacer.decide(now, WORK) {
                    PaceDecision::Start(_) => break,
                    PaceDecision::WaitUntil(at) => now = at,
                    other => panic!("{other:?}"),
                }
            }
            let pending = sim.pacer.pending.expect("started");
            sim.pacer.on_present_called(sim.frames, now, now + 20 * US);
            sim.frames += 1;
            pending
        }
        let t = DELL.period_ns;
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        assert!(!sim.pacer.after_unwarmed, "a warm stream");
        let last = sim.pacer.last_target_ns.expect("a frame");
        sim.pacer.after_repeat = true;
        let late = started_from(&mut sim, last + t);
        assert!(late.target_ns >= last + 2 * t, "late for its own");
        assert!(late.lead.unwarmed_gap);
        assert!(!sim.pacer.after_repeat, "spent");
        sim.pacer.after_repeat = true;
        let on_time = started_from(&mut sim, late.target_ns);
        assert_eq!(on_time.target_ns, late.target_ns + t);
        assert!(!on_time.lead.unwarmed_gap);
        let warm = started_from(&mut sim, on_time.target_ns + t);
        assert!(warm.target_ns >= on_time.target_ns + 2 * t);
        assert!(!warm.lead.unwarmed_gap);
    }

    /// F-841 on a stream slower than the display (every third refresh of
    /// the DELL's path, not after idle) whose frames are all unwarmed, the
    /// pacer told, with the DELL's shallow landings: only its repeats and
    /// the frames right after them are marked, so the rest are read as a
    /// warm stream's are (rule 4, F-781's limit: the floor at 1 on nearly
    /// every frame either way), and the reserve reads all but a few of its
    /// readings. Were every frame after an unwarmed one marked, a third of
    /// the readings would wait in guard runs, read by neither the floor nor
    /// the reserve (6,160 of 19,232 on 16 seeds, the floor at 1 on 3 % of
    /// frames). On writing (4 seeds x 1,200 frames): warm 4,793 frames at
    /// 1, told 4,726, 44 marked, 40 planned again, 24 of 4,808 readings
    /// held. Printed with `--nocapture`.
    #[test]
    fn a_slow_unwarmed_stream_is_marked_only_at_its_repeats() {
        let t = DELL.period_ns;
        let mut arms = Vec::new();
        for told in [false, true] {
            let (mut below, mut marked, mut replans, mut off, mut readings) = (0, 0, 0, 0, 0);
            for seed in 1..=4_u64 {
                let mut sim = dell_path();
                sim.seed = 0x9E37_79B9_7F4A_7C15_u64.wrapping_mul(seed);
                while sim.now < BASE + 2_000 * MS {
                    sim.run(1);
                }
                if told {
                    sim.unwarmed_of = Some(|_| true);
                    // The told plan itself: the gate never trips (F-856).
                    sim.pacer.prewarm_gate_open = true;
                    sim.late_start = 900 * US;
                }
                sim.shallow = Some((250, 500));
                let before = sim.pacer.counts();
                let from = sim.readings.len();
                for _ in 0..1_200 {
                    sim.after_idle(2 * t);
                    below += u64::from(sim.pacer.floor().unwrap_or(i64::MAX) < 2);
                    marked += u64::from(sim.pacer.pending.is_some_and(|p| p.lead.unwarmed_gap));
                }
                replans += sim.pacer.counts().unwarmed_replans - before.unwarmed_replans;
                readings += sim.readings.len() - from;
                off += sim.readings[from..]
                    .iter()
                    .filter(|reading| reading.landing == Landing::Off)
                    .count();
            }
            let case = format!(
                "told {told}: {below} frames below 2, {marked} marked, {replans} planned again, \
                 {off} of {readings} readings held"
            );
            println!("F-841 slow stream, {case}");
            arms.push((below, marked, replans, off, readings, case));
        }
        let (warm, told) = (&arms[0], &arms[1]);
        assert_eq!((warm.1, warm.2), (0, 0), "{}", warm.5);
        assert!(told.2 > 0, "{}", told.5);
        assert!(told.1 <= 2 * told.2, "{}", told.5);
        assert!(told.3 * 50 < told.4, "{}", told.5);
        assert!(told.0 * 10 >= warm.0 * 9, "{} / {}", told.5, warm.5);
    }

    /// F-841: a planned repeat's guard run, on the DELL's path at its lowest
    /// (2), readings at 1. A repeat's frame below the lowest opens a run of
    /// [`REPEAT_GUARD_READINGS`] with no skip's mark set (one held run
    /// counted), and the next frames wait with it, up to the one that
    /// leaves the run as long as a lone frame's that held nothing (F-806):
    /// a run that held readings all the same, so a reading at the lowest
    /// ends it as a dropped run, a running recheck read inconclusive. With
    /// a skip's mark set, a steady frame opens the guard's
    /// [`FLOOR_DROP_READINGS`], and a repeat's frame its own run still,
    /// whose last reading lowers the floor to 1.
    #[test]
    fn a_planned_unwarmed_repeats_guard_run_waits_its_readings() {
        let t = DELL.period_ns;
        let mut sim = dell_path_at_its_lowest();
        let steady = a_steady_frame(&sim);
        let repeat = Unread {
            lead: Lead {
                unwarmed_gap: true,
                ..steady.lead
            },
            ..steady
        };
        let counts = sim.pacer.counts();
        let mut previous = sim.pacer.window.newest();
        let mut read = |sim: &mut Sim, frame: &Unread, late: i64| {
            let presented = previous + t;
            let held = sim
                .pacer
                .shallow_reading(frame, presented, Some(previous), late, false);
            previous = presented;
            held
        };
        assert_eq!(sim.pacer.judge_from, None);
        let running = Some(Recheck::Running {
            tries: 0,
            once: false,
            fast: false,
        });
        sim.pacer.recheck = running;
        assert!(read(&mut sim, &repeat, 1), "the repeat's: held");
        // Held so far, the run needs as many more as a lone frame's that
        // held nothing.
        let held = REPEAT_GUARD_READINGS - (LONE_GUARD_READINGS - 1);
        for reading in 1..held {
            assert!(read(&mut sim, &steady, 1), "reading {reading}: held");
        }
        assert_eq!(sim.pacer.shallow, Some((1, LONE_GUARD_READINGS - 1)));
        assert!(!read(&mut sim, &steady, 2), "at the lowest: read");
        let after = sim.pacer.counts();
        assert_eq!(
            (sim.pacer.shallow, after.shallow_held, after.shallow_dropped),
            (None, counts.shallow_held + 1, counts.shallow_dropped + 1),
            "held {held}: dropped"
        );
        assert_eq!(
            sim.pacer.recheck,
            Some(Recheck::Armed {
                tries: 1,
                once: false,
                fast: false
            })
        );
        sim.pacer.judge_from = Some(steady.target_ns);
        assert!(read(&mut sim, &steady, 1));
        assert_eq!(sim.pacer.shallow, Some((1, FLOOR_DROP_READINGS - 1)));
        assert!(!read(&mut sim, &steady, 2));
        assert!(read(&mut sim, &repeat, 1));
        assert_eq!(sim.pacer.shallow, Some((1, REPEAT_GUARD_READINGS - 1)));
        let held: Vec<bool> = (1..REPEAT_GUARD_READINGS)
            .map(|_| read(&mut sim, &steady, 1))
            .collect();
        let last = held.len() - 1;
        assert!(held[..last].iter().all(|&held| held) && !held[last]);
        assert_eq!(
            (sim.pacer.shallow, sim.pacer.window.floor()),
            (None, Some(1)),
            "the last lowers the floor"
        );
    }

    /// F-806's mark on a lone frame's run that held nothing goes with the
    /// run: cleared unread by a path's floor starting again, the next run
    /// (a skip's, here) is no lone frame's, so a reading at the lowest after
    /// its held one ends it as a dropped run.
    #[test]
    fn a_lone_frames_run_cleared_unread_leaves_no_mark() {
        let t = DELL.period_ns;
        let mut sim = dell_path_at_its_lowest();
        let (lone, steady) = (a_frame_after_idle(&sim), a_steady_frame(&sim));
        let counts = sim.pacer.counts();
        let previous = sim.pacer.window.newest();
        let presented = previous + (IDLE_GAP_PERIODS + 1) * t;
        assert!(
            !sim.pacer
                .shallow_reading(&lone, presented, Some(previous), 1, false)
        );
        assert_eq!(sim.pacer.shallow, Some((1, LONE_GUARD_READINGS - 1)));
        sim.pacer.start_path_floor();
        assert_eq!(sim.pacer.shallow, None);
        sim.pacer.judge_from = Some(steady.target_ns);
        assert!(
            sim.pacer
                .shallow_reading(&steady, presented + t, Some(presented), 1, false)
        );
        assert!(!sim.pacer.shallow_reading(
            &steady,
            presented + 2 * t,
            Some(presented + t),
            2,
            false
        ));
        assert_eq!(
            sim.pacer.counts().shallow_dropped,
            counts.shallow_dropped + 1
        );
    }

    /// F-841: a warm plan the call minimum holds, led for an unwarmed frame
    /// above that minimum, is led as E asks: neither held nor held at the
    /// minimum, so its landing tells E what any frame's does. One held for
    /// a key since left stays held.
    #[test]
    fn an_unwarmed_lead_off_the_call_minimum_is_not_held() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
            panic!("a wait");
        };
        let plan = sim.pacer.plan.expect("a plan");
        let at_minimum = Plan {
            lead: Lead {
                held: true,
                held_at_minimum: true,
                ..plan.lead
            },
            ..plan
        };
        let led = sim.pacer.led_unwarmed(at_minimum, WORK);
        assert!(led.reserve_ns > plan.reserve_ns, "led longer");
        assert!(
            !led.lead.held && !led.lead.held_at_minimum,
            "{:?}",
            led.lead
        );
        let left = Plan {
            lead: Lead {
                held: true,
                held_at_minimum: false,
                ..plan.lead
            },
            ..plan
        };
        let led = sim.pacer.led_unwarmed(left, WORK);
        assert!(led.lead.held && !led.lead.held_at_minimum, "{:?}", led.lead);
    }

    /// F-841: a plan led for an unwarmed frame, then led again off the
    /// ceiling (a check dropped in its wait), loses its mark with the lead:
    /// an unwarmed frame at its start is led for one again, not started on
    /// the warm lead.
    #[test]
    fn off_the_ceiling_an_unwarmed_frame_is_led_again() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
            panic!("a wait");
        };
        let led = sim
            .pacer
            .led_unwarmed(sim.pacer.plan.expect("a plan"), WORK);
        assert!(led.led_unwarmed);
        let off = sim.pacer.off_ceiling(led, WORK);
        assert!(!off.led_unwarmed);
        assert!(off.reserve_ns < led.reserve_ns, "led warm");
        assert_eq!(sim.pacer.led_unwarmed(off, WORK).reserve_ns, led.reserve_ns);
    }

    /// F-841: an unwarmed frame's warmth bit is spent by its G-time, so a
    /// frame the pacer never called (an unpaced one) 64 ids on, whose
    /// G-time comes with no present call, is read as warm.
    #[test]
    fn an_unwarmed_frames_bit_is_spent_by_its_g_time() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.unwarmed_of = Some(|id| id == 2_000);
        sim.late_start = 900 * US;
        sim.run(2_010);
        let pushed = (sim.pacer.gpu.pushed(), sim.pacer.gpu_unwarmed.pushed());
        assert_eq!(pushed.1, 1, "frame 2000's G-time kept apart");
        sim.pacer.on_gpu_time(2_064, 300 * US);
        let now = (sim.pacer.gpu.pushed(), sim.pacer.gpu_unwarmed.pushed());
        assert_eq!(now, (pushed.0 + 1, pushed.1));
    }

    /// F-841: a frame's present call writes its warmth bit either way, so a
    /// bit an unwarmed frame left behind (its G-time never came) does not
    /// route the G-time of the warmed frame 64 ids on.
    #[test]
    fn a_bit_left_by_an_unwarmed_frame_is_cleared_by_the_next_call() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        sim.pacer.unwarmed_ids |= 1 << ((sim.frames + 10) % 64);
        let pushed = sim.pacer.gpu_unwarmed.pushed();
        sim.run(100);
        assert_eq!(sim.pacer.gpu_unwarmed.pushed(), pushed);
        assert_eq!(sim.pacer.unwarmed_ids, 0);
    }

    /// F-841: a plan already led as long as an unwarmed lead asks (at the
    /// ceiling, say) is not led again for an unwarmed frame: its start
    /// stands, and it is judged on the unwarmed G-time it is now led for.
    #[test]
    fn an_unwarmed_frame_led_as_long_already_is_judged_on_its_g_time() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
            panic!("a wait");
        };
        let plan = sim.pacer.plan.expect("a plan");
        let long = Plan {
            reserve_ns: plan.reserve_ns + 2 * MS as i64,
            ..plan
        };
        let led = sim.pacer.led_unwarmed(long, WORK);
        assert!(led.led_unwarmed);
        assert_eq!(
            (led.reserve_ns, led.start_ns, led.call_ns),
            (long.reserve_ns, long.start_ns, long.call_ns)
        );
        let unwarmed = sim.pacer.unwarmed_prediction().map(|gpu| gpu.predicted_ns);
        assert_eq!(
            unwarmed,
            Some(1_550 * US),
            "the warmed 0.3 ms plus the prior"
        );
        assert_eq!(led.lead.gpu_predicted_ns, unwarmed);
    }

    /// F-841: a measurement arm's fixed lead, and a plan other than the
    /// GPU-end one, read an unwarmed frame as warm: it is planned as any,
    /// and its G-time joins the warmed prediction.
    #[test]
    fn a_fixed_lead_or_another_plan_reads_unwarmed_frames_as_warm() {
        const fn every_16th(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(16)
        }
        for case in ["fixed lead", "one-sided"] {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            if case == "fixed lead" {
                sim.pacer.set_fixed_lead(Some(signed_ms(1)));
            } else {
                sim.pacer.set_plan(PacePlan::OneSided);
            }
            sim.unwarmed_of = Some(every_16th);
            // The told plan itself: the gate never trips (F-856).
            sim.pacer.prewarm_gate_open = true;
            sim.late_start = 900 * US;
            sim.run(2_400);
            let counts = sim.pacer.counts();
            assert_eq!(counts.unwarmed_starts, 25, "{case}");
            assert_eq!(counts.unwarmed_replans, 0, "{case}");
            assert_eq!(sim.pacer.gpu_unwarmed.pushed(), 0, "{case}");
        }
    }

    /// F-841: every frame unwarmed at its first wake and warm at the next
    /// (the host's second chance at a start the pacer moved): the first is
    /// planned again, and each after it, led for an unwarmed frame from its
    /// plan because the one before was planned again or started unwarmed,
    /// starts on its target. The positive control: led only after an
    /// unwarmed start (`after_unwarmed` cleared after a warm one), every
    /// frame is planned again, a repeat a frame.
    #[test]
    fn frames_warmed_at_a_second_chance_are_planned_again_once() {
        const fn from_2000(id: u64) -> bool {
            id >= 2_000
        }
        for control in [false, true] {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            sim.unwarmed_of = Some(from_2000);
            // The told plan itself: the gate never trips (F-856).
            sim.pacer.prewarm_gate_open = true;
            sim.late_start = 900 * US;
            sim.rewarmed = true;
            sim.run(2_000);
            let frames = sim.starts.len();
            let before = sim.pacer.counts();
            while sim.frames < 2_400 {
                let starts = sim.pacer.counts().unwarmed_starts;
                sim.run(1);
                if control && sim.pacer.counts().unwarmed_starts == starts {
                    sim.pacer.after_unwarmed = false;
                }
            }
            let counts = sim.pacer.counts();
            let replans = counts.unwarmed_replans - before.unwarmed_replans;
            let repeats = sim.glass_repeats(frames - 1);
            let case = format!(
                "control {control}: {replans} planned again, {repeats} repeats, {counts:?}"
            );
            println!("F-841 {case}");
            if control {
                assert!(replans >= 390, "{case}");
                assert!(repeats >= 390, "{case}");
                continue;
            }
            assert_eq!(replans, 1, "{case}");
            assert_eq!(repeats, 1, "{case}");
            assert_eq!(sim.pacer.floor(), Some(1), "{case}");
        }
    }

    /// F-841: an unwarmed G-time read after its frame's reading (a stream
    /// slower than the display: the next present, whose poll reads it,
    /// comes a refresh after the reading) still joins the unwarmed frames':
    /// the frame's warmth is kept by id from its present call. The warmed
    /// prediction does not move, and the unwarmed frames' learns.
    #[test]
    fn an_unwarmed_g_time_read_after_its_reading_stays_apart() {
        const fn every_4th(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(4)
        }
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.unwarmed_of = Some(every_4th);
        // The told plan itself: the gate never trips (F-856).
        sim.pacer.prewarm_gate_open = true;
        sim.late_start = 900 * US;
        sim.run(2_000);
        let warm = sim.pacer.gpu_prediction();
        let pushed = (sim.pacer.gpu.pushed(), sim.pacer.gpu_unwarmed.pushed());
        for _ in 0..400 {
            let at = sim.now + sim.period;
            sim.deliver(at);
            sim.run(1);
        }
        let pushed = (
            sim.pacer.gpu.pushed() - pushed.0,
            sim.pacer.gpu_unwarmed.pushed() - pushed.1,
        );
        let case = format!(
            "pushed (warm, unwarmed) {pushed:?}, {:?}",
            sim.pacer.counts()
        );
        println!("F-841 {case}");
        assert_eq!(sim.pacer.gpu_prediction(), warm, "{case}");
        assert!(pushed.1 >= 98, "{case}");
        assert!(pushed.0 >= 297 && pushed.0 <= 300, "{case}");
        let own = sim.pacer.unwarmed_prediction().map(|own| own.predicted_ns);
        assert_eq!(own, Some(1_200 * US), "{case}");
    }

    /// F-841: a stream never warmed whose G-time steps after the warmed
    /// prediction is made (down from 1.2 ms to 0.3, and up) is led as
    /// today's, frame by frame from the step: once [`GPU_TIMES`] unwarmed
    /// G-times have come with no warmed one, they join the warmed
    /// prediction too, which would otherwise freeze on the first eight (and
    /// a step down could never shorten the lead); once twice that came, the
    /// warmed prediction alone plans them (a step up counted once).
    #[test]
    fn a_stream_never_warmed_follows_a_g_time_step_as_todays() {
        for (from, to) in [(1_200 * US, 300 * US), (300 * US, 1_200 * US)] {
            let mut never = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, from);
            never.unwarmed_of = Some(|_| true);
            never.gpu.push((2_000, to));
            let mut today = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, from);
            today.gpu.push((2_000, to));
            never.run(4_000);
            today.run(4_000);
            let leads = |sim: &Sim| -> Vec<(i64, Option<u64>)> {
                sim.starts[2_000..]
                    .iter()
                    .map(|start| (start.reserve_ns, start.gpu_predicted_ns))
                    .collect()
            };
            let case = format!(
                "G {from} -> {to}: {:?} / {:?}",
                &leads(&never)[..2],
                &leads(&today)[..2]
            );
            println!("F-841 {case}");
            assert_eq!(never.pacer.gpu_prediction(), Some(to), "{case}");
            assert_eq!(leads(&never), leads(&today), "{case}");
        }
    }

    /// F-841: the unwarmed frames' prediction is their excess over the
    /// warmed one, so a step in the warmed frames' G-time (0.3 ms to 0.6)
    /// moves it at once: the unwarmed frames after the step are planned at
    /// 0.6 + 0.9 ms from the first after it, and none lands a GPU miss.
    #[test]
    fn the_unwarmed_prediction_follows_a_warmed_g_time_step() {
        const fn every_16th(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(16)
        }
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.unwarmed_of = Some(every_16th);
        // The told plan itself: the gate never trips (F-856).
        sim.pacer.prewarm_gate_open = true;
        sim.late_start = 900 * US;
        sim.gpu.push((3_000, 600 * US));
        sim.run(3_000);
        let readings = sim.readings.len();
        sim.run(1_000);
        let planned: Vec<_> = (3_000..sim.starts.len())
            .filter(|&id| every_16th(id as u64))
            .map(|id| sim.starts[id].gpu_predicted_ns)
            .collect();
        let gpu_misses = sim.readings[readings..]
            .iter()
            .filter(|reading| reading.landing == Landing::GpuMiss)
            .count();
        let case = format!("{gpu_misses} GPU misses, {planned:?}");
        println!("F-841 {case}");
        assert!(planned.len() >= 50, "{case}");
        assert!(planned.iter().all(|&gpu| gpu == Some(1_500 * US)), "{case}");
        assert_eq!(gpu_misses, 0, "{case}");
    }

    /// F-841: a frame planned again for a late wake and unwarmed at its new
    /// start is planned again once more for its unwarmed lead, and waits
    /// for that start: it was not woken late. Before, a second plan started
    /// at once, up to a refresh before its start.
    #[test]
    fn a_frame_planned_again_waits_for_its_unwarmed_start() {
        const fn every_16th(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(16)
        }
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.unwarmed_of = Some(every_16th);
        // The told plan itself: the gate never trips (F-856).
        sim.pacer.prewarm_gate_open = true;
        sim.late_start = 900 * US;
        sim.run(2_401);
        let PaceDecision::WaitUntil(start) = sim.pacer.decide(sim.now, WORK) else {
            panic!("a wait");
        };
        let late = start + WORK;
        let PaceDecision::WaitUntil(moved) = sim.pacer.decide_with(late, WORK, None, Warmth::Warm)
        else {
            panic!("planned again");
        };
        assert!(moved > late);
        let replans = sim.pacer.counts().unwarmed_replans;
        let decision = sim.pacer.decide_with(moved, WORK, None, Warmth::Unwarmed);
        let PaceDecision::WaitUntil(led) = decision else {
            panic!("{decision:?}");
        };
        assert!(led > moved);
        assert_eq!(sim.pacer.counts().unwarmed_replans, replans + 1);
        assert!(matches!(
            sim.pacer.decide_with(led, WORK, None, Warmth::Unwarmed),
            PaceDecision::Start(_)
        ));
    }

    /// F-841: a stream never warmed (the pre-warm on, its hook never in
    /// time) is planned as today's, whose G-time holds the late start: its
    /// first G-times make the prediction, which the unwarmed frames' own
    /// then follows, and once both are learned every frame is led as a
    /// warmed stream of that G-time is, and lands on time.
    #[test]
    fn a_stream_never_warmed_is_planned_as_todays() {
        let mut never = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        never.unwarmed_of = Some(|_| true);
        never.late_start = 900 * US;
        let mut today = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 1_200 * US);
        never.run(3_000);
        today.run(3_000);
        let leads = |sim: &Sim| -> Vec<(i64, Option<u64>)> {
            sim.starts[2_500..]
                .iter()
                .map(|start| (start.reserve_ns, start.gpu_predicted_ns))
                .collect()
        };
        let case = format!(
            "{:?} / {:?}, {:?}",
            never.pacer.counts(),
            today.pacer.counts(),
            &leads(&never)[..4]
        );
        println!("F-841 {case}");
        assert_eq!(never.pacer.gpu_prediction(), Some(1_200 * US), "{case}");
        assert_eq!(leads(&never), leads(&today), "{case}");
        assert_eq!(never.pacer.floor(), Some(1), "{case}");
        assert!(
            never.readings[2_000..]
                .iter()
                .all(|reading| reading.late == 1),
            "{case}"
        );
    }

    /// F-841: a present deadline's frame decided unwarmed at its start keeps
    /// the deadline's target and its warm lead: it starts as a warm one
    /// would, its G-time still the unwarmed frames'.
    #[test]
    fn a_present_deadlines_unwarmed_frame_keeps_its_target() {
        let t = DELL.period_ns;
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        let at = sim.now + 20 * t;
        let start = sim.pacer.present_start(sim.now, WORK, at).expect("a start");
        let mut warm = sim.pacer.clone();
        let PaceDecision::Start(warmed) = warm.decide_for(start, WORK, Some(at)) else {
            panic!("starts");
        };
        let PaceDecision::Start(unwarmed) =
            sim.pacer
                .decide_with(start, WORK, Some(at), Warmth::Unwarmed)
        else {
            panic!("starts");
        };
        assert_eq!(unwarmed, warmed);
        assert!(sim.pacer.pending.expect("started").lead.unwarmed);
        assert_eq!(sim.pacer.counts().unwarmed_replans, 0);
        // Counted (F-841 ruling (c)); the warm one is not. Not led, it was
        // not planned on the prior (ruling (d)).
        assert_eq!(sim.pacer.counts().unwarmed_deadline_starts, 1);
        assert_eq!(warm.counts().unwarmed_deadline_starts, 0);
        assert_eq!(sim.pacer.counts().unwarmed_prior_starts, 0);
    }

    /// F-841 rulings (c) and (d): after a clear, a stream's unwarmed frames
    /// are planned on [`UNWARMED_GPU_PRIOR`] until [`crate::GPU_KNOWN_MIN`]
    /// of their own G-times are known, and counted so; one whose late start
    /// outruns the prior lands a GPU miss, counted as an unwarmed one. Here
    /// every 16th frame is unwarmed, its late start 3 ms (the prior is 1.25
    /// ms): its first ones miss, and none once their own G-time is learned.
    /// The gate held open: this counts, the gate's tests trip.
    #[test]
    fn unwarmed_frames_on_the_prior_and_their_gpu_misses_are_counted() {
        const fn every_16th_from_2_000(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(16)
        }
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.pacer.prewarm_gate_open = true;
        sim.unwarmed_of = Some(every_16th_from_2_000);
        sim.late_start = 3 * MS;
        sim.run(2_000);
        let from = sim.readings.len();
        sim.run(400);
        let counts = sim.pacer.counts();
        let misses = |sim: &Sim, from: usize| {
            sim.readings[from..]
                .iter()
                .filter(|reading| reading.landing == Landing::GpuMiss)
                .count() as u64
        };
        let case = format!("{counts:?}");
        let known = crate::GPU_KNOWN_MIN as u64;
        assert!(
            (known..=known + 2).contains(&counts.unwarmed_prior_starts),
            "{case}"
        );
        assert!(counts.unwarmed_gpu_misses >= 1, "{case}");
        assert_eq!(counts.unwarmed_gpu_misses, misses(&sim, from), "{case}");
        let (later, before) = (sim.readings.len(), counts);
        sim.run(1_600);
        let counts = sim.pacer.counts();
        assert_eq!(misses(&sim, later), 0, "{counts:?}");
        assert_eq!(counts.unwarmed_gpu_misses, before.unwarmed_gpu_misses);
        assert_eq!(counts.unwarmed_prior_starts, before.unwarmed_prior_starts);
        // A new path clears the G-times: its first ones are on the prior
        // again.
        sim.pacer.clear_gpu();
        sim.run(800);
        let again = sim.pacer.counts().unwarmed_prior_starts - before.unwarmed_prior_starts;
        assert!((known..=known + 2).contains(&again), "{again}");
    }

    /// F-858: a frame planned again for an unwarmed lead, then moved on its
    /// acquire, drained the targets it left empty and the ones its move
    /// stepped over, both of the queue behind an older late reading: the
    /// move adds to the repeat's count, not over it.
    #[test]
    fn a_repeated_frame_moved_on_its_acquire_keeps_both_counts() {
        let t = DELL.period_ns;
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        let PaceDecision::WaitUntil(start) = sim.pacer.decide(sim.now, WORK) else {
            panic!("a wait");
        };
        let decision = sim.pacer.decide_with(start, WORK, None, Warmth::Unwarmed);
        let PaceDecision::WaitUntil(moved) = decision else {
            panic!("planned again: {decision:?}");
        };
        let decision = sim.pacer.decide_with(moved, WORK, None, Warmth::Unwarmed);
        assert!(matches!(decision, PaceDecision::Start(_)), "{decision:?}");
        let pending = sim.pacer.pending.expect("started");
        assert_eq!(
            sim.pacer.moved,
            Some((pending.target_ns, 1)),
            "the repeat's"
        );
        // Its drawable held 2 ms, given half a refresh past its call: moved
        // a refresh.
        let acquired = pending.call_ns + t / 2;
        let start = sim
            .pacer
            .on_acquired(acquired - 2 * MS, acquired)
            .expect("moved");
        assert_eq!(start.target_ns, pending.target_ns + t);
        assert_eq!(
            sim.pacer.moved,
            Some((pending.target_ns + t, 2)),
            "the repeat's target and the move's"
        );
    }

    /// F-858: a frame moved on its acquire, then the next planned again for
    /// an unwarmed lead before a reading came: the repeat adds the target it
    /// left empty to the move's count (a repeat is no miss: no reading of
    /// its own asks for it), the move's part kept to the moved frame's
    /// target, so a late reading takes only what drained behind it.
    #[test]
    fn a_repeat_after_a_move_adds_to_its_count() {
        let t = DELL.period_ns;
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        let mut now = sim.now;
        let first = loop {
            match sim.pacer.decide(now, WORK) {
                PaceDecision::Start(start) => break start,
                PaceDecision::WaitUntil(at) => now = at,
                other => panic!("{other:?}"),
            }
        };
        let acquired = first.call_ns + t / 2;
        let moved = sim
            .pacer
            .on_acquired(acquired - 2 * MS, acquired)
            .expect("moved");
        assert_eq!(sim.pacer.moved, Some((moved.target_ns, 1)), "the move's");
        sim.pacer
            .on_present_called(sim.frames, acquired, acquired + 20 * US);
        sim.frames += 1;
        let PaceDecision::WaitUntil(start) = sim.pacer.decide(acquired + 20 * US, WORK) else {
            panic!("a wait");
        };
        let decision = sim.pacer.decide_with(start, WORK, None, Warmth::Unwarmed);
        let PaceDecision::WaitUntil(again) = decision else {
            panic!("planned again: {decision:?}");
        };
        let decision = sim.pacer.decide_with(again, WORK, None, Warmth::Unwarmed);
        assert!(matches!(decision, PaceDecision::Start(_)), "{decision:?}");
        let repeat = sim.pacer.pending.expect("started");
        assert_eq!(
            repeat.target_ns,
            moved.target_ns + 2 * t,
            "a target left empty"
        );
        assert_eq!(
            sim.pacer.moved,
            Some((repeat.target_ns, 2)),
            "the move's target and the repeat's"
        );
        assert_eq!(
            sim.pacer.moved_waiting,
            Some((moved.target_ns, 1)),
            "the move's part, to its target"
        );
        // A reading two refreshes late takes the targets drained behind its
        // frame: one planned before the move, both; the moved frame's own,
        // the repeat's only (its move's stepped targets lie before it); the
        // repeat's own, none.
        let floor = sim.pacer.floor().expect("a floor");
        let skip_after = |target_ns: u64| {
            let mut pacer = sim.pacer.clone();
            pacer.skip_due = 0;
            pacer.judge_from = None;
            let frame = Unread {
                target_ns,
                ..a_steady_frame(&sim)
            };
            pacer.judge(
                &frame,
                floor + 2,
                floor,
                Landing::GpuMiss,
                target_ns,
                None,
                false,
            );
            (pacer.skip_due, pacer.judge_from, pacer.moved_waiting)
        };
        assert_eq!(
            skip_after(moved.target_ns - t),
            (0, Some(repeat.target_ns), None)
        );
        assert_eq!(skip_after(moved.target_ns), (1, None, None));
        assert_eq!(skip_after(repeat.target_ns), (2, None, None));
    }

    /// One warmed frame in 32 from frame 2,000 on (F-856): the wake mostly
    /// misses.
    const fn warm_one_in_32(id: u64) -> bool {
        id >= 2_000 && !id.is_multiple_of(32)
    }

    /// F-856: a pre-warm that warms one frame in 32 (late start 0.9 ms, the
    /// DELL) costs a repeat at each switch from a warmed frame to an
    /// unwarmed one, far over the share. The gate switches it off at its
    /// fourth repeat, at once moves the warmed prediction to the unwarmed
    /// one (no GPU miss on the way: every frame then finds the GPU asleep,
    /// told warm), and switches it on 4 s later; each trip within a minute
    /// of its re-arm doubles the wait, up to 64 s. The repeats stay counted
    /// through a trip, so a failed re-arm trips at its first while those
    /// before are within the span (the frames of the waits do not count in
    /// the share); after the 64 s wait none is, and it takes four. Over
    /// three minutes: 6 trips, the repeats counted a trip printed, and
    /// every repeat on the glass one the gate counted. Back on, the warmed
    /// prediction still holds the G-times of the frames that slept, so the
    /// unwarmed frames' excess is learned short for a while and some land
    /// as GPU misses (F-871): counted, they end the
    /// re-arm as the repeats do. The positive control, the gate held open:
    /// a repeat at every warmed frame. And the pre-warm switched off by the
    /// host from the start: the plan before it. Printed with `--nocapture`.
    #[test]
    fn a_prewarm_that_mostly_misses_is_switched_off_with_a_backoff() {
        let mut arms = Vec::new();
        for (name, open, off) in [
            ("gated", false, false),
            ("open", true, false),
            ("off", false, true),
        ] {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            sim.pacer.prewarm_gate_open = open;
            sim.unwarmed_of = Some(warm_one_in_32);
            sim.late_start = 900 * US;
            sim.run(2_000);
            if off {
                sim.pacer.set_prewarm(false, sim.now);
                sim.armed = false;
            }
            let (frames, readings, begin) = (sim.starts.len(), sim.readings.len(), sim.now);
            let mut doublings = Vec::new();
            let mut per_trip = Vec::new();
            let (mut offs, mut counted) = (0, sim.pacer.prewarm_gate.counted);
            while sim.now < begin + 180_000 * MS {
                sim.run(1);
                let counts = sim.pacer.counts();
                if counts.prewarm_offs > offs {
                    offs = counts.prewarm_offs;
                    let gate = sim.pacer.prewarm_gate;
                    doublings.push(gate.doublings);
                    per_trip.push(gate.counted - counted);
                    counted = gate.counted;
                }
            }
            let counts = sim.pacer.counts();
            let repeats = sim.glass_repeats(frames - 1);
            let gpu_misses = sim.readings[readings..]
                .iter()
                .filter(|reading| reading.landing == Landing::GpuMiss)
                .count() as u64;
            let case = format!(
                "{name}: {repeats} repeats, {gpu_misses} GPU misses, trips {doublings:?}, \
                 counted a trip {per_trip:?}, {counts:?}"
            );
            println!("F-856 {case}");
            arms.push((repeats, gpu_misses, counts, doublings, case, per_trip));
        }
        let (gated, open, off) = (&arms[0], &arms[1], &arms[2]);
        assert_eq!(gated.3, [0, 1, 2, 3, 4, 4], "{}", gated.4);
        // The first trip and the one after the 64 s wait: four each; the
        // failed re-arms between, the first repeat or so.
        let four = PREWARM_TRIP_REPEATS as u64;
        assert_eq!((gated.5[0], gated.5[5]), (four, four), "{}", gated.4);
        assert!(gated.5[1..5].iter().all(|&n| n <= 2), "{}", gated.4);
        assert_eq!(gated.2.prewarm_offs, 6, "{}", gated.4);
        assert_eq!(gated.2.prewarm_failed_rearms, 5, "{}", gated.4);
        // Every GPU miss is an unwarmed frame's, counted. That alone would
        // admit one on the way off (a frame armed before the trip, read
        // after); the equality and the bound below hold it: every repeat on
        // the glass counted, four a trip at most on average.
        assert_eq!(gated.1, gated.2.unwarmed_gpu_misses, "{}", gated.4);
        assert_eq!(
            gated.0,
            gated.2.unwarmed_replans + gated.2.unwarmed_gpu_misses,
            "{}",
            gated.4
        );
        assert!(gated.0 <= 4 * gated.2.prewarm_offs, "{}", gated.4);
        assert_eq!((off.0, off.1), (0, 0), "{}", off.4);
        assert!(open.0 >= 10 * gated.0, "{} / {}", open.4, gated.4);
        assert_eq!(open.2.prewarm_offs, 0, "{}", open.4);
        assert_eq!(off.2.prewarm_offs, 0, "{}", off.4);
        assert_eq!(off.2.unwarmed_starts, 0, "{}", off.4);
    }

    /// F-856, manager ruling 2026-12-13 (A): a pre-warm that mostly misses
    /// (one warmed frame in 32), held at the 64 s wait, trips at four repeats
    /// a cycle on both displays: the frames planned in the wait do not count
    /// in the share. Counted, the wait's frames would be the span's and the
    /// re-arm would take the share's count (9 on the panel, 11 on the DELL).
    #[test]
    fn a_failing_prewarm_at_the_cap_trips_at_four_a_cycle() {
        for display in [PANEL, DELL] {
            let mut sim = Sim::gpu_end(display, 1, 850 * US as i64, 600 * US, 300 * US);
            sim.unwarmed_of = Some(warm_one_in_32);
            sim.late_start = 900 * US;
            sim.pacer.set_prewarm(true, sim.now);
            sim.run(2_000);
            let begin = sim.now;
            let (mut offs, mut counted) = (0, sim.pacer.prewarm_gate.counted);
            let mut trips = Vec::new();
            while sim.now < begin + 480_000 * MS {
                sim.run(1);
                if sim.pacer.counts().prewarm_offs > offs {
                    offs = sim.pacer.counts().prewarm_offs;
                    let gate = sim.pacer.prewarm_gate;
                    trips.push((gate.doublings, gate.counted - counted));
                    counted = gate.counted;
                }
            }
            // A trip after a 64 s wait: the one before it at the cap.
            let at_cap: Vec<_> = trips
                .windows(2)
                .filter(|pair| pair[0].0 == PREWARM_DOUBLINGS)
                .map(|pair| pair[1].1)
                .collect();
            assert!(at_cap.len() >= 3, "{display:?}: {trips:?}");
            assert!(
                at_cap
                    .iter()
                    .all(|&counted| counted == PREWARM_TRIP_REPEATS as u64),
                "{display:?}: {trips:?}"
            );
        }
    }

    /// F-856: a pre-warm that misses under one frame in
    /// [`PREWARM_TRIP_SHARE`] is never switched off: one unwarmed frame every
    /// 1,024 repeats each, about 9.7 in a minute on the DELL and 7.0 on the
    /// panel, under the bar's 9.9 and 7.2. Counted with the repeat that ends
    /// the span, ten and eight would come in a minute, over it. The control:
    /// one every 512 trips it on both (and its failed re-arms keep it off
    /// most of the run).
    #[test]
    fn a_prewarm_that_misses_under_the_share_is_never_switched_off() {
        const fn every_1_024th(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(1_024)
        }
        const fn every_512th(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(512)
        }
        for display in [DELL, PANEL] {
            let mut offs = Vec::new();
            for of in [every_1_024th as fn(u64) -> bool, every_512th] {
                let mut sim = Sim::gpu_end(display, 1, 850 * US as i64, 600 * US, 300 * US);
                sim.unwarmed_of = Some(of);
                sim.late_start = 900 * US;
                sim.run(42_000);
                let counts = sim.pacer.counts();
                offs.push((counts.prewarm_offs, counts.unwarmed_replans));
            }
            // Under the share: on through the run, a repeat at every one.
            assert_eq!(offs[0].0, 0, "{display:?}: under the share: {offs:?}");
            assert!(offs[0].1 >= 30, "{display:?}: {offs:?}");
            assert!(offs[1].0 >= 1, "{display:?}: the control: {offs:?}");
        }
    }

    /// A gate holding `marks` (instant in ms, frame, wait in ms), the oldest
    /// first, counting from `since` (F-856's unit tests).
    fn gate_of(since: Option<(u64, u64, u64)>, marks: &[(u64, u64, u64)]) -> PrewarmGate {
        let mark = |(at_ms, frame, wait_ms): (u64, u64, u64)| PrewarmMark {
            at_ns: at_ms * MS,
            frame,
            wait_ns: wait_ms * MS,
        };
        let mut gate = PrewarmGate {
            since: since.map(mark),
            ..PrewarmGate::default()
        };
        for &held in marks {
            gate.repeats[usize::from(gate.next)] = mark(held);
            gate.next = ((usize::from(gate.next) + 1) % PREWARM_RING) as u8;
            gate.held = (gate.held + 1).min(PREWARM_RING as u8);
        }
        gate
    }

    /// F-856: the frames a span planned are counted from the id read at its
    /// start, between the repeat before it and the oldest within it as their
    /// instants fall; from the host's switch on when that came within the
    /// span; from the window's first frame with nothing before. Four repeats
    /// within the span, the three before the newest against 3,000 frames:
    /// the span from 40 s, between a repeat at 20 s (frame 0) and the oldest
    /// within it at 60 s (frame 4,000), starts at frame 2,000. A trip's wait
    /// after the repeat before is cut out of the reading (manager ruling
    /// 2026-12-13 (A)): no frame is planned on there.
    #[test]
    fn the_frames_a_span_planned_are_counted_from_its_start() {
        let s = 1_000;
        let at = |newest: u64| {
            [
                (60 * s, 4_000, 0),
                (70 * s, 4_200, 0),
                (80 * s, 4_400, 0),
                (100 * s, newest, 0),
            ]
        };
        let gate =
            |before: Option<(u64, u64, u64)>, since: Option<(u64, u64, u64)>, newest: u64| {
                let marks: Vec<_> = before.into_iter().chain(at(newest)).collect();
                gate_of(since, &marks).over_share(100 * s * MS, newest)
            };
        let before = Some((20 * s, 0, 0));
        // From frame 2,000: 2,999 frames trip, 3,000 do not (more than one
        // in 1,000 is the bar). Read at the oldest within (4,000) or the
        // repeat before (0), these would go the other way.
        assert!(gate(before, None, 4_999));
        assert!(!gate(before, None, 5_000));
        // The switch on within the span: from its frame.
        assert!(gate(None, Some((50 * s, 2_500, 0)), 5_499));
        assert!(!gate(None, Some((50 * s, 2_500, 0)), 5_500));
        // Before the span, as a repeat before it is.
        assert!(gate(None, Some((20 * s, 0, 0)), 4_999));
        assert!(!gate(None, Some((20 * s, 0, 0)), 5_000));
        // Nothing before: from the window's first frame.
        assert!(gate(None, None, 2_999) && !gate(None, None, 3_000));
        // The repeat before tripped a wait of 30 s: of the 40 s to the oldest,
        // 10 are on, and the span's start (20 s in) falls in the wait, so it
        // starts at that repeat's frame: 2,999 trip, 3,000 do not. Read over
        // the whole 40 s, it would start at frame 2,000.
        assert!(gate(Some((20 * s, 0, 30 * s)), None, 2_999));
        assert!(!gate(Some((20 * s, 0, 30 * s)), None, 3_000));
        // A wait of 10 s: 30 s on, the start 10 s into them: frame 1,333.
        assert!(gate(Some((20 * s, 0, 10 * s)), None, 4_332));
        assert!(!gate(Some((20 * s, 0, 10 * s)), None, 4_333));
        // A wait still running at the host's on, alike.
        assert!(gate(None, Some((20 * s, 0, 30 * s)), 2_999));
        assert!(!gate(None, Some((20 * s, 0, 30 * s)), 3_000));
        // Three within the span trip nothing, however few the frames.
        let three = gate_of(None, &[(80 * s, 1, 0), (90 * s, 1, 0), (100 * s, 1, 0)]);
        assert!(!three.over_share(100 * s * MS, 1));
        // A ring full within the span trips, however many the frames.
        let full: Vec<_> = (0..PREWARM_RING as u64)
            .map(|at| (at, 1_000_000, 0))
            .collect();
        assert!(gate_of(None, &full).over_share((PREWARM_RING as u64 - 1) * MS, 1_000_000));
        // A ring that wrapped: the repeat before the span read from it. 36
        // old ones (one a second from 1 s, frame 10 a second), then four
        // within the span from 40 s: from frame 360 at 36 s to 1,000 at 70
        // s, the span starts at frame 435; 3,434 frames trip, 3,435 do not.
        let wrapped = |newest: u64| {
            let old = (1..=36).map(|at_s| (at_s * s, at_s * 10, 0));
            let within = [
                (70 * s, 1_000, 0),
                (80 * s, 1_500, 0),
                (90 * s, 2_000, 0),
                (100 * s, newest, 0),
            ];
            let marks: Vec<_> = old.chain(within).collect();
            gate_of(None, &marks).over_share(100 * s * MS, newest)
        };
        assert!(wrapped(3_434) && !wrapped(3_435));
        // Instants out of order (a reading's behind a later plan's) and ids
        // below the span's start (read from a switch on at frame 50,000):
        // no overflow; no frames, the floor trips.
        let disordered = gate_of(
            Some((0, 50_000, 0)),
            &[
                (20_000, 9_000, 0),
                (60_000, 4_000, 0),
                (60_500, 4_100, 0),
                (60_400, 4_200, 0),
                (60_600, 10, 0),
            ],
        );
        assert!(disordered.over_share(60_600 * MS, 10));
        // A wait longer than to the oldest: nothing on between, no division.
        let all_wait = gate_of(
            Some((0, 0, 100 * s)),
            &[
                (60 * s, 10, 0),
                (61 * s, 10, 0),
                (62 * s, 10, 0),
                (63 * s, 10, 0),
            ],
        );
        assert!(all_wait.over_share(63 * s * MS, 10));
    }

    /// F-856, manager ruling 2026-12-13 (A): the frames planned while a
    /// trip holds the pre-warm off do not count in the share. A trip's wait
    /// is read at the first repeat after it, its frames as their instants
    /// fall; the host's on within a wait cuts out the rest of it from there,
    /// and one after it, none.
    #[test]
    fn a_trips_wait_is_cut_out_of_the_frames_counted() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.pacer.set_prewarm(true, sim.now);
        sim.run(2_000);
        for at in 0..PREWARM_TRIP_REPEATS as u64 {
            sim.pacer.prewarm_repeat(sim.now + at * MS);
        }
        let rearm = sim.pacer.prewarm_gate.rearm_ns.expect("a trip");
        let (trip_ns, trip_frame) = sim.pacer.prewarm_gate.off_from.expect("its wait");
        assert_eq!(sim.pacer.prewarm_gate.nth(0).wait_ns, rearm - trip_ns);
        // Past the span after the wait: the repeat trips nothing.
        while sim.now < rearm + PREWARM_TRIP_SPAN_NS + MS {
            sim.run(1);
        }
        let called = sim.pacer.last_called_id.expect("frames");
        sim.pacer.prewarm_repeat(sim.now);
        let gate = sim.pacer.prewarm_gate;
        let read = (called - trip_frame) as u128 * u128::from(rearm - trip_ns)
            / u128::from(sim.now - trip_ns);
        assert_eq!(gate.off_frames, read as u64);
        // 4 s of frames at 165 Hz: 660.
        assert!((600..720).contains(&gate.off_frames), "{}", gate.off_frames);
        assert_eq!(gate.nth(0).frame, called - gate.off_frames);
        assert_eq!(gate.off_from, None);
        // The host's off and on within a wait: counted from the on, the
        // rest of the wait cut out from there.
        let mut at = 0;
        while sim.pacer.counts().prewarm_offs == 1 && at < 2 * PREWARM_RING as u64 {
            at += 1;
            sim.pacer.prewarm_repeat(sim.now + at * MS);
        }
        assert_eq!(sim.pacer.counts().prewarm_offs, 2);
        let rearm = sim.pacer.prewarm_gate.rearm_ns.expect("a trip");
        sim.pacer.set_prewarm(false, rearm - 1_000 * MS);
        sim.pacer.set_prewarm(true, rearm - 1_000 * MS);
        let called = sim.pacer.last_called_id.expect("frames");
        let gate = sim.pacer.prewarm_gate;
        assert_eq!(gate.off_from, Some((rearm - 1_000 * MS, called)));
        assert_eq!(gate.since.map(|since| since.wait_ns), Some(1_000 * MS));
        // After the wait, none.
        sim.pacer.set_prewarm(false, rearm + MS);
        sim.pacer.set_prewarm(true, rearm + MS);
        let gate = sim.pacer.prewarm_gate;
        assert_eq!(gate.off_from, None);
        assert_eq!(gate.since.map(|since| since.wait_ns), Some(0));
        // A window the host has not switched yet: its first on, while a
        // trip's wait runs, starts nothing; after it, the counting starts
        // and the wait is read.
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        for at in 0..PREWARM_TRIP_REPEATS as u64 {
            sim.pacer.prewarm_repeat(sim.now + at * MS);
        }
        let rearm = sim.pacer.prewarm_gate.rearm_ns.expect("a trip");
        sim.pacer.set_prewarm(true, rearm - MS);
        assert_eq!(sim.pacer.prewarm_gate.since, None);
        assert!(sim.pacer.prewarm_gate.off_from.is_some());
        while sim.now < rearm + 1_000 * MS {
            sim.run(1);
        }
        assert_eq!(sim.pacer.prewarm_gate.held, 4);
        sim.pacer.set_prewarm(true, sim.now);
        let gate = sim.pacer.prewarm_gate;
        assert_eq!(gate.off_from, None);
        assert_eq!(gate.held, 0, "the repeats before the count dropped");
        assert!(gate.off_frames > 600, "{}", gate.off_frames);
        let called = sim.pacer.last_called_id.expect("frames");
        assert_eq!(
            gate.since.map(|since| since.frame),
            Some(called - gate.off_frames)
        );
    }

    /// F-856: the host's switch holds the pre-warm off whatever the gate
    /// says, moves the warmed prediction to the unwarmed one as it goes off,
    /// and on again gives the gate back, a trip's wait still running.
    #[test]
    fn the_hosts_switch_holds_the_prewarm_off() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        assert!(sim.pacer.prewarm(sim.now), "on from the start");
        let warm = sim.pacer.gpu_prediction().expect("a prediction");
        let cold = sim
            .pacer
            .unwarmed_prediction()
            .expect("the prior's")
            .predicted_ns;
        assert_eq!(cold, warm + UNWARMED_GPU_PRIOR_NS);
        assert_eq!(sim.pacer.unwarmed_gpu_prediction(), Some(cold));
        sim.pacer.set_prewarm(false, sim.now);
        assert!(!sim.pacer.prewarm(u64::MAX - 1));
        assert_eq!(
            sim.pacer.gpu_prediction(),
            Some(cold),
            "the frames to come are cold"
        );
        sim.pacer.set_prewarm(false, sim.now);
        assert_eq!(sim.pacer.gpu_prediction(), Some(cold), "once");
        sim.pacer.set_prewarm(true, sim.now);
        assert!(sim.pacer.prewarm(sim.now));
        // A trip's wait runs through the switch.
        sim.unwarmed_of = Some(warm_one_in_32);
        sim.late_start = 900 * US;
        assert!(sim.run_until(2_000, |sim| sim.pacer.counts().prewarm_offs == 1));
        let rearm = sim.pacer.prewarm_gate.rearm_ns.expect("a re-arm");
        sim.pacer.set_prewarm(false, sim.now);
        sim.pacer.set_prewarm(true, sim.now);
        assert!(!sim.pacer.prewarm(rearm - 1));
        assert!(sim.pacer.prewarm(rearm));
        // Repeats read while the trip holds it off count nothing.
        for at in 0..PREWARM_TRIP_REPEATS as u64 {
            sim.pacer.prewarm_repeat(rearm - 1 - at);
        }
        assert_eq!(sim.pacer.counts().prewarm_offs, 1);
        assert_eq!(sim.pacer.prewarm_gate.rearm_ns, Some(rearm));
    }

    /// Starts the Sim's next frame decided `warmth`, the pacer driven
    /// directly (no reading comes), and makes its present call.
    fn start_decided(sim: &mut Sim, warmth: Warmth) {
        let mut now = sim.now;
        loop {
            match sim.pacer.decide_with(now, WORK, None, warmth) {
                PaceDecision::Start(_) => break,
                PaceDecision::WaitUntil(at) => now = at,
                other => panic!("{other:?}"),
            }
        }
        sim.pacer.on_present_called(sim.frames, now, now + 20 * US);
        sim.frames += 1;
        sim.now = now + 20 * US;
    }

    /// F-856: while the host holds the pre-warm off, a frame it armed
    /// before and tells [`Warmth::Unwarmed`] is planned as a warm one, the
    /// warmed prediction already the unwarmed one: not led the excess
    /// twice, nor planned again. And repeats of frames armed before, read
    /// after, trip nothing: the switch stays off.
    #[test]
    fn frames_told_unwarmed_while_it_is_off_are_planned_warm() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        sim.pacer.set_prewarm(false, sim.now);
        let before = sim.pacer.counts();
        for _ in 0..2 * PREWARM_TRIP_REPEATS {
            start_decided(&mut sim, Warmth::Warm);
            let mut warm = sim.pacer.clone();
            let mut now = sim.now;
            loop {
                let decision = sim.pacer.decide_with(now, WORK, None, Warmth::Unwarmed);
                assert_eq!(decision, warm.decide_with(now, WORK, None, Warmth::Warm));
                match decision {
                    PaceDecision::Start(_) => break,
                    PaceDecision::WaitUntil(at) => now = at,
                    other => panic!("{other:?}"),
                }
            }
            assert!(!sim.pacer.pending.expect("started").lead.unwarmed);
            sim.pacer.on_present_called(sim.frames, now, now + 20 * US);
            sim.frames += 1;
            sim.now = now + 20 * US;
        }
        let counts = sim.pacer.counts();
        assert_eq!(
            counts.unwarmed_replans, before.unwarmed_replans,
            "{counts:?}"
        );
        for at in 0..2 * PREWARM_TRIP_REPEATS as u64 {
            sim.pacer.prewarm_repeat(sim.now + at * MS);
        }
        assert_eq!(sim.pacer.counts().prewarm_offs, 0);
        assert!(!sim.pacer.prewarm(u64::MAX - 1));
    }

    /// F-856: the frame whose re-plan trips the gate is led for its
    /// unwarmed G-time once: planned before the trip moves the warmed
    /// prediction to the unwarmed one. So is the frame after it, which the
    /// host no longer arms: planned on the moved prediction, not led for an
    /// unwarmed one on top. Both as with the gate held open.
    #[test]
    fn a_trip_at_a_replan_leads_its_frame_once() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.run(2_000);
        for at in 1..PREWARM_TRIP_REPEATS as u64 {
            sim.pacer.prewarm_repeat(sim.now - at * MS);
        }
        let mut open = sim.pacer.clone();
        open.prewarm_gate_open = true;
        let mut steps = Vec::new();
        for (pacer, gated) in [(&mut sim.pacer, true), (&mut open, false)] {
            let PaceDecision::WaitUntil(start) = pacer.decide(sim.now, WORK) else {
                panic!("a wait");
            };
            let PaceDecision::WaitUntil(again) =
                pacer.decide_with(start, WORK, None, Warmth::Unwarmed)
            else {
                panic!("planned again");
            };
            assert_eq!(pacer.counts().prewarm_offs, u64::from(gated));
            // The host re-reads the gate at the re-plan: off, it un-arms.
            let warmth = if pacer.prewarm(again) {
                Warmth::Unwarmed
            } else {
                Warmth::Warm
            };
            let PaceDecision::Start(first) = pacer.decide_with(again, WORK, None, warmth) else {
                panic!("starts");
            };
            let returned = first.call_ns + 20 * US;
            pacer.on_present_called(sim.frames, first.call_ns, returned);
            let mut now = returned;
            let next = loop {
                match pacer.decide(now, WORK) {
                    PaceDecision::Start(next) => break next,
                    PaceDecision::WaitUntil(at) => now = at,
                    other => panic!("{other:?}"),
                }
            };
            steps.push((again, first, next));
        }
        assert_eq!(steps[0], steps[1]);
    }

    /// F-856: a re-arm that lasts [`PREWARM_TRIP_SPAN`] starts the wait from
    /// [`PREWARM_FIRST_GAP`] again; a trip within the span of its re-arm
    /// doubles it and counts a failed re-arm. The repeats stay counted
    /// through a trip: the failing re-arm trips at its first.
    #[test]
    fn a_rearm_that_lasts_the_span_starts_the_wait_again() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        // Under a minute of frames, and none planned between the repeats:
        // four at once are over the share.
        sim.run(2_000);
        let trip = |pacer: &mut Pacer, at: u64| {
            for step in 0..PREWARM_TRIP_REPEATS as u64 {
                pacer.prewarm_repeat(at + step * MS);
            }
            pacer.prewarm_gate.rearm_ns.expect("a re-arm")
        };
        let first_gap = PREWARM_FIRST_GAP_NS;
        let rearm = trip(&mut sim.pacer, sim.now);
        assert_eq!(rearm, sim.now + 3 * MS + first_gap);
        let failed = trip(&mut sim.pacer, rearm + 1_000 * MS);
        assert_eq!(failed, rearm + 1_000 * MS + 2 * first_gap);
        assert_eq!(sim.pacer.counts().prewarm_failed_rearms, 1);
        let lasted = trip(&mut sim.pacer, failed + PREWARM_TRIP_SPAN_NS + MS);
        assert_eq!(lasted, failed + PREWARM_TRIP_SPAN_NS + 4 * MS + first_gap);
        assert_eq!(sim.pacer.prewarm_gate.doublings, 0);
        let counts = sim.pacer.counts();
        assert_eq!((counts.prewarm_offs, counts.prewarm_failed_rearms), (3, 1));
    }

    /// F-856: a window older than the span counts the frames planned within
    /// it, from the host's switch on at its start (on while on): after 12,000
    /// frames on the DELL (73 s), repeats one a millisecond trip at the
    /// eleventh (ten before it against the span's 9,900 frames). The
    /// control, no switch at the start: the frames from the window's first,
    /// 12,000, take three more.
    #[test]
    fn a_window_older_than_the_span_counts_the_spans_frames() {
        let mut taken = [0, 0];
        for (switched, taken) in [true, false].into_iter().zip(&mut taken) {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            if switched {
                sim.pacer.set_prewarm(true, sim.now);
            }
            sim.run(12_000);
            while sim.pacer.counts().prewarm_offs == 0 && *taken < 2 * PREWARM_RING as u64 {
                *taken += 1;
                sim.pacer.prewarm_repeat(sim.now + *taken * MS);
            }
        }
        assert_eq!(taken[0], 11, "{taken:?}");
        assert!(taken[1] >= taken[0] + 2, "the control: {taken:?}");
    }

    /// F-856: the host's switch counts the share from its on: after a minute
    /// and more of frames, four repeats at once trip a pre-warm switched
    /// off and on just before (the frames since are few), not one left on
    /// (the frames of the span are many).
    #[test]
    fn the_share_counts_from_the_hosts_switch_on() {
        for off in [true, false] {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            sim.run(12_000);
            if off {
                sim.pacer.set_prewarm(false, sim.now);
                sim.pacer.set_prewarm(true, sim.now);
            }
            sim.run(100);
            for at in 0..PREWARM_TRIP_REPEATS as u64 {
                sim.pacer.prewarm_repeat(sim.now + at * MS);
            }
            assert_eq!(sim.pacer.counts().prewarm_offs, u64::from(off), "off {off}");
        }
    }

    /// F-856: the host's switch off forgets the repeats counted: three
    /// before an off and on, one after, trip nothing; the control, four
    /// with no off between, trips it.
    #[test]
    fn the_hosts_off_forgets_the_repeats_counted() {
        for off in [true, false] {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            sim.run(2_000);
            for at in 0..PREWARM_TRIP_REPEATS as u64 - 1 {
                sim.pacer.prewarm_repeat(sim.now + at * MS);
            }
            if off {
                sim.pacer.set_prewarm(false, sim.now);
                sim.pacer.set_prewarm(true, sim.now);
            }
            sim.pacer.prewarm_repeat(sim.now + 10 * MS);
            assert_eq!(
                sim.pacer.counts().prewarm_offs,
                u64::from(!off),
                "off {off}"
            );
        }
    }

    /// F-856: the host's switch off while a trip holds the pre-warm off
    /// moves the warmed prediction no further: the trip moved it to the
    /// unwarmed one already, and moved again it would lead the next frames
    /// an unwarmed excess too long. The control, off at the re-arm: on
    /// again, it moves it.
    #[test]
    fn the_hosts_off_in_a_trips_wait_moves_the_prediction_once() {
        for during in [true, false] {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            // Under a minute of frames: four repeats at once trip.
            sim.run(2_000);
            for at in 0..PREWARM_TRIP_REPEATS as u64 {
                sim.pacer.prewarm_repeat(sim.now + at * MS);
            }
            assert_eq!(sim.pacer.counts().prewarm_offs, 1);
            let rearm = sim.pacer.prewarm_gate.rearm_ns.expect("a re-arm");
            let tripped = sim.pacer.gpu_prediction().expect("a prediction");
            sim.pacer
                .set_prewarm(false, if during { rearm - 1 } else { rearm });
            assert_eq!(sim.pacer.prewarm_gate.held, 0, "the repeats dropped");
            let after = sim.pacer.gpu_prediction().expect("a prediction");
            if during {
                assert_eq!(after, tripped);
            } else {
                assert!(after > tripped, "{after} / {tripped}");
            }
        }
    }

    /// F-856: off the GPU-end plan no frame is planned unwarmed, so the
    /// host's switch off leaves the G-time prediction as it is.
    #[test]
    fn the_switch_off_moves_nothing_off_the_gpu_end_plan() {
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.pacer.set_plan(PacePlan::OneSided);
        sim.run(2_000);
        let before = sim.pacer.gpu_prediction();
        assert!(before.is_some());
        sim.pacer.set_prewarm(false, sim.now);
        assert_eq!(sim.pacer.gpu_prediction(), before);
    }

    /// F-856: an unwarmed frame read as a GPU miss is a repeat the gate
    /// counts, beside one planned again. Every 16th frame unwarmed with a 3
    /// ms late start, on the prior (1.25 ms): each is planned again and
    /// misses, so the gate trips by the second's miss, with fewer than four
    /// planned again.
    #[test]
    fn unwarmed_gpu_misses_count_toward_the_gate() {
        const fn every_16th_from_2_000(id: u64) -> bool {
            id >= 2_000 && id.is_multiple_of(16)
        }
        let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
        sim.unwarmed_of = Some(every_16th_from_2_000);
        sim.late_start = 3 * MS;
        sim.run(2_000);
        assert!(sim.run_until(400, |sim| sim.pacer.counts().prewarm_offs == 1));
        let counts = sim.pacer.counts();
        assert!(counts.unwarmed_gpu_misses >= 1, "{counts:?}");
        assert!(
            counts.unwarmed_replans < PREWARM_TRIP_REPEATS as u64,
            "{counts:?}"
        );
    }

    /// F-446: a present deadline holds no plan. Its decide drops a plan
    /// held for other demand and writes nothing more while it waits; once
    /// the deadline leaves, the next frame is planned as if it had never
    /// been there.
    #[test]
    fn a_present_deadline_holds_nothing_while_it_waits() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deliver(sim.now + 250 * MS);
        let untouched = sim.pacer.clone();
        assert!(matches!(
            sim.pacer.decide(sim.now, WORK),
            PaceDecision::WaitUntil(_)
        ));
        assert!(sim.pacer.plan.is_some(), "input's plan, held");
        let at = sim.now + 20 * t;
        let decision = sim.pacer.decide_for(sim.now, WORK, Some(at));
        let solved = untouched.present_start(sim.now, WORK, at);
        assert_eq!(decision, PaceDecision::WaitUntil(solved.expect("a start")));
        assert_eq!(format!("{:?}", sim.pacer), format!("{untouched:?}"));
        let later = sim.now + 3 * t;
        let mut never = untouched;
        assert_eq!(sim.pacer.decide(later, WORK), never.decide(later, WORK));
        assert_eq!(format!("{:?}", sim.pacer), format!("{never:?}"));
    }

    /// F-446: a skip due is taken when a present deadline's frame starts,
    /// less the refreshes its wait passed: with two due, a deadline the
    /// first target reaches aims two refreshes later, one a refresh on
    /// aims one later, and one two or three on aims at its own target. In
    /// each the skip is spent and readings are judged from the frame on.
    /// Input in the wait takes the skip whole.
    #[test]
    fn a_skip_due_is_served_by_a_present_deadlines_wait() {
        let t = DELL.period_ns;
        for (waits, shift) in [(0, 2), (1, 1), (2, 0), (3, 0)] {
            let mut sim = dell(600 * US);
            sim.run(200);
            assert_eq!(sim.pacer.skip_due, 0);
            let first = first_feasible(&sim);
            sim.pacer.skip_due = 2;
            let wanted = first + waits * t;
            let at = sim.pacer.glass_on(wanted, sim.pacer.floor()) - t / 3;
            let start = present_frame(&mut sim, at);
            assert!(sim.present_waits <= 1, "waits {waits}: woken to its start");
            assert!(!sim.pacer.after_idle(start.target_ns), "waits {waits}");
            assert_eq!(start.target_ns, wanted + shift * t, "waits {waits}");
            assert_eq!(sim.pacer.skip_due, 0, "waits {waits}");
            assert_eq!(sim.pacer.judge_from, Some(start.target_ns));
        }
        let mut sim = dell(600 * US);
        sim.run(200);
        let first = first_feasible(&sim);
        sim.pacer.skip_due = 2;
        let at = sim.pacer.glass_on(first + 3 * t, sim.pacer.floor());
        assert!(matches!(
            sim.pacer.decide_for(sim.now, WORK, Some(at)),
            PaceDecision::WaitUntil(_)
        ));
        assert_eq!(sim.pacer.skip_due, 2, "the wait takes nothing");
        sim.run(1);
        let start = sim.starts.last().expect("input's frame");
        assert_eq!(start.target_ns, first + 2 * t, "input: whole");
    }

    /// F-446 mid-slew down: the newest frame's glass offset 3 T over a
    /// floor of 1 (as after the floor fell), the glass of the target on the
    /// after-idle edge still slews down from it and stands above the glass
    /// of the next target, which takes the floor's offset at once. A
    /// deadline between the two takes the target on the edge, which
    /// reaches it first; a search from the floor's offset alone would aim
    /// two refreshes later.
    #[test]
    fn a_present_deadline_mid_slew_takes_the_target_before_the_edge() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        let last = sim.pacer.last_target_ns.expect("a frame");
        sim.pacer.glass.offset_ns = 3 * t;
        sim.pacer.glass.glass_ns = last + 3 * t;
        let floor = sim.pacer.floor();
        assert_eq!(floor, Some(1));
        assert_eq!(sim.pacer.queue_ns(floor), 4 * t, "three drawables + 1");
        let edge = last + 4 * t;
        let (on, past) = (
            sim.pacer.glass_on(edge, floor),
            sim.pacer.glass_on(edge + t, floor),
        );
        assert!(on > past, "the glass goes back across the edge");
        let at = past + (on - past) / 2;
        let start = present_frame(&mut sim, at);
        assert_eq!(start.target_ns, edge);
        assert_eq!(start.glass_ns, on);
    }

    /// F-446: a host woken late inside the start's tolerance (up to half
    /// the work) still starts the frame on the target it waited for: the
    /// solve counts a start that late as on time, as `decide` does. Woken
    /// later, the frame takes the next target, which still reaches the
    /// deadline, and waits for its start. Neither is a late wake's replan.
    #[test]
    fn a_present_deadline_woken_inside_the_tolerance_keeps_its_target() {
        let t = DELL.period_ns;
        for (late, next) in [
            (0, false),
            (300 * US, false),
            (WORK / 2, false),
            (2 * MS, true),
        ] {
            let mut sim = dell(600 * US);
            sim.run(200);
            sim.deliver(sim.now + 250 * MS);
            let at = sim.now + 20 * t;
            let start = sim.pacer.present_start(sim.now, WORK, at).expect("a start");
            let (plan, _) = sim.pacer.present_plan_of(sim.now, WORK, at);
            let replans = sim.pacer.counts().replans;
            sim.deliver(start + late);
            match sim.pacer.decide_for(sim.now, WORK, Some(at)) {
                PaceDecision::Start(started) => {
                    assert!(!next, "late {late}");
                    assert_eq!(started.target_ns, plan.target_ns, "late {late}");
                }
                PaceDecision::WaitUntil(wait) => {
                    assert!(next, "late {late}");
                    assert_eq!(wait, start + t);
                }
                other => panic!("{other:?}"),
            }
            assert_eq!(sim.pacer.counts().replans, replans, "late {late}");
        }
    }

    /// F-446: the wait is solved again at every decide, so what changes in
    /// it moves the frame: a floor read at 2 in the wait, after a rest
    /// (where the frame takes the floor's offset at once), starts the
    /// frame a refresh earlier for the same deadline.
    #[test]
    fn a_floor_read_in_a_present_deadlines_wait_moves_its_frame() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.deliver(sim.now + 250 * MS);
        let at = sim.now + 20 * t;
        let PaceDecision::WaitUntil(first) = sim.pacer.decide_for(sim.now, WORK, Some(at)) else {
            panic!("a wait");
        };
        sim.pacer.raise_floor(2, sim.now);
        let PaceDecision::WaitUntil(moved) = sim.pacer.decide_for(sim.now, WORK, Some(at)) else {
            panic!("a wait");
        };
        assert_eq!(moved, first - t);
        let start = present_frame(&mut sim, at);
        assert_eq!(start.glass_ns - start.target_ns, 2 * t);
        assert!(start.glass_ns >= at && start.glass_ns - at < t);
    }

    /// F-446: a rise check due is taken by a present deadline's frame, as
    /// by any frame's: the wait is solved to the start of a call at the
    /// ceiling, and the start plans the check, on the deadline's target
    /// (its wait served the skip that came with the rise).
    #[test]
    fn a_rise_check_due_is_taken_by_a_present_deadlines_frame() {
        let t = DELL.period_ns;
        let mut sim = with_a_check();
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let wanted = first_feasible(&sim) + 2 * t;
        let at = sim.pacer.glass_on(wanted, sim.pacer.floor()) - t / 3;
        let solved = sim.pacer.present_start(sim.now, WORK, at).expect("a start");
        assert_eq!(solved, add_signed(wanted, -ceiling) - WORK);
        let start = present_frame(&mut sim, at);
        assert!(sim.pacer.check.is_some_and(|check| check.planned));
        assert_eq!(start.target_ns, wanted);
        assert_eq!(start.reserve_ns, ceiling);
        assert_eq!(start.call_ns, add_signed(wanted, -ceiling));
    }

    /// Decide `pacer` by hand from `now`, waking on time, until a frame
    /// starts, for a present deadline or (`None`) as a plain frame. More
    /// than [`DECIDE_BUDGET`] decides fails the test.
    fn by_hand(pacer: &mut Pacer, mut now: u64, present: Option<u64>) -> PaceStart {
        for _ in 0..DECIDE_BUDGET {
            match pacer.decide_for(now, WORK, present) {
                PaceDecision::Start(start) => return start,
                PaceDecision::WaitUntil(at) => now = at,
                other => panic!("{other:?} at {now}"),
            }
        }
        panic!("no frame started in {DECIDE_BUDGET} decides, at {now}");
    }

    /// F-446: a present deadline's frame on a target starts as a plain
    /// frame on it does and takes the same writes when it starts (the
    /// reserve's warm schedule: E's anchor on the key's first warm plan and
    /// the recent median; the skip, probe and check): from every frame of
    /// a GPU-end run on each display after the first, from a fresh key
    /// through E's anchor and a GPU time step, the pacer after a plain
    /// frame and after a present deadline at that frame's glass are the
    /// same.
    #[test]
    fn a_present_deadlines_frame_starts_as_a_plain_frame_on_its_target() {
        for (display, depth) in [(DELL, 1), (PANEL, 2), (LG, 1)] {
            let mut sim = Sim::gpu_end(display, depth, 0, MS, 1_400 * US);
            sim.gpu.push((80, 2_600 * US));
            let (mut unanchored, mut anchored) = (false, false);
            // From the first frame's anchor on: before it, a present
            // deadline's targets move with the clock (`present_plan_of`).
            sim.run(1);
            for frame in 1..160 {
                let mut plain = sim.pacer.clone();
                let mut present = sim.pacer.clone();
                let started = by_hand(&mut plain, sim.now, None);
                let solved = by_hand(&mut present, sim.now, Some(started.glass_ns));
                assert_eq!(solved, started, "frame {frame}");
                assert_eq!(
                    format!("{present:?}"),
                    format!("{plain:?}"),
                    "frame {frame}"
                );
                unanchored |= started.margin_ns.is_none();
                anchored |= unanchored && started.margin_ns.is_some();
                sim.run(1);
            }
            assert!(anchored, "E anchored in the run");
        }
    }

    /// F-446: on a new display's grid, before any frame (no phase yet), a
    /// present deadline's targets stand through its own, not the clock's:
    /// its wait takes one wake, an early wake parks on the same start, and
    /// a work over a refresh (a start tolerance over half of one, Neon,
    /// F-446 round 2) takes no more; its frame lands within a refresh at or
    /// after the deadline, and its start anchors the grid at its target, as
    /// a plain first frame's does.
    #[test]
    fn a_present_deadline_on_a_new_grid_anchors_it() {
        let t = DELL.period_ns;
        for work in [WORK, t + MS, 2 * t - 2] {
            for tenths in [0, 3, 7] {
                let case = format!("work {work} {tenths}/10");
                let mut pacer = call_pacer();
                pacer.follow(DELL);
                let at = BASE + 20 * t + tenths * t / 10;
                let (mut now, mut waits) = (BASE, 0);
                let start = loop {
                    match pacer.decide_for(now, work, Some(at)) {
                        PaceDecision::Start(start) => break start,
                        PaceDecision::WaitUntil(wake) => {
                            assert!(wake > now, "{case}");
                            let early = now + (wake - now) / 2;
                            assert_eq!(
                                pacer.decide_for(early, work, Some(at)),
                                PaceDecision::WaitUntil(wake),
                                "{case}: an early wake"
                            );
                            (now, waits) = (wake, waits + 1);
                            assert!(waits <= 1, "{case}: {waits} waits");
                        }
                        other => panic!("{other:?}"),
                    }
                };
                assert!(start.glass_ns >= at && start.glass_ns - at < t, "{case}");
                assert_eq!(pacer.grid.provisional_ns, Some(start.target_ns), "{case}");
            }
        }
    }

    /// F-446: a present deadline's frame never starts before the started
    /// frame's present call instant (rule 2's gate). A heavy frame's next
    /// start falls before it (its call made 2 ms early): the solve parks on
    /// the call instant itself, holding no plan, and the frame starts there
    /// on the next refresh.
    #[test]
    fn a_present_deadlines_start_waits_for_the_started_frames_call() {
        let mut pacer = call_pacer();
        pacer.follow(DELL);
        let t = DELL.period_ns;
        let work = t + MS;
        let PaceDecision::Start(first) = pacer.decide(BASE, work) else {
            panic!("the first frame starts at once")
        };
        let early = first.call_ns - 2 * MS;
        pacer.on_present_called(1, early, early);
        let at = first.glass_ns + 1;
        let untouched = pacer.clone();
        assert_eq!(pacer.present_start(early, work, at), Some(first.call_ns));
        assert_eq!(
            pacer.decide_for(early, work, Some(at)),
            PaceDecision::WaitUntil(first.call_ns)
        );
        assert_eq!(format!("{pacer:?}"), format!("{untouched:?}"), "no write");
        let PaceDecision::Start(second) = pacer.decide_for(first.call_ns, work, Some(at)) else {
            panic!("the gate opens at frame 1's call instant")
        };
        assert_eq!(second.target_ns, first.target_ns + t);
    }

    /// F-508 council (Opus F1): a present deadline far past the after-idle
    /// edge is led cold on its own target, whatever the first plan its solve
    /// starts from: one not after idle (parked right after a frame) lends
    /// it nothing, and one after idle (parked a rest later) lends it its
    /// cold lead, which is the target's own (one lead a parked solve). The
    /// one-sided plan, whose cold lead (1 ms) is shorter than its warm one
    /// (4 ms).
    #[test]
    fn a_far_present_deadline_is_led_cold_whatever_its_first_plan() {
        let t = PANEL.period_ns;
        let mut sim = Sim::gpu_end(PANEL, 2, 0, MS, 1_000 * US);
        sim.pacer.set_plan(PacePlan::OneSided);
        sim.pacer.set_fixed_lead(Some(signed_us(1_000)));
        sim.gpu.push((300, 4_000 * US));
        sim.run(1_200);
        let (warm, _) = sim.pacer.lead_of(false);
        let (cold, _) = sim.pacer.lead_of(true);
        assert_eq!((warm, cold), (signed_us(4_000), signed_us(1_000)));
        let floor = sim.pacer.floor();
        let last = sim.pacer.last_target_ns.expect("a frame");
        let far = last + 10 * t;
        assert!(sim.pacer.after_idle(far));
        let at = sim.pacer.glass_on(far, floor);
        let tolerance = PACE_MAX_SPIN_NS.max(WORK / 2);
        for (now, first_idle) in [(sim.now, false), (last + 4 * t, true)] {
            let first = sim.pacer.plan_at_of(now - tolerance, WORK);
            assert_eq!(first.after_idle, first_idle);
            let (plan, _) = sim.pacer.present_plan_of(now, WORK, at);
            assert_eq!(
                (plan.target_ns, plan.after_idle, plan.reserve_ns),
                (far, true, cold),
                "first plan after idle: {first_idle}"
            );
        }
    }

    /// F-446: a frame planned between the warm and cold starts of the
    /// target on the after-idle edge (its warm lead aims past the edge, its
    /// cold lead back onto it) is a frame after idle: led cold on the first
    /// target past the edge. A cold lead shorter than the warm one never
    /// takes it back onto the edge's target, whose queue is not empty (Neon,
    /// F-446 council). A plain frame's plan and a present deadline's both.
    /// The one-sided plan's cold lead drops its G-time rise (here 3 ms over
    /// a 1 ms baseline); the GPU-end plan's is no shorter than its warm one
    /// once the G-time is predicted (F-508 council C-2).
    #[test]
    fn a_cold_lead_never_reaches_back_across_the_after_idle_edge() {
        let t = PANEL.period_ns;
        let mut sim = Sim::gpu_end(PANEL, 2, 0, MS, 1_000 * US);
        sim.pacer.set_plan(PacePlan::OneSided);
        sim.pacer.set_fixed_lead(Some(signed_us(1_000)));
        sim.gpu.push((300, 4_000 * US));
        sim.run(1_200);
        let warm = sim.starts.last().expect("a frame").reserve_ns;
        let (cold, _) = sim.pacer.lead_of(true);
        assert_eq!((warm, cold), (signed_us(4_000), signed_us(1_000)));
        let floor = sim.pacer.floor();
        let last = sim.pacer.last_target_ns.expect("a frame");
        let anchor = sim.pacer.grid().anchor_ns().expect("an anchor");
        assert_eq!((last - anchor) % t, 0);
        // On the exact grid, and on one whose anchor came a nanosecond or
        // an eighth of a refresh late, where the edge's refresh is still
        // not after idle (F-710): the reach-back row is led at the cold
        // lead itself (F-710 gap check r2-2).
        for late in [0, 1, t / 8] {
            let mut pacer = sim.pacer.clone();
            if late > 0 {
                pacer.grid.observe(anchor + late);
            }
            let edge = last + pacer.queue_ns(floor) + late;
            assert!(!pacer.after_idle(edge) && pacer.after_idle(edge + t));
            let (cold, _) = pacer.lead_of(true);
            // Between the edge's warm and cold starts.
            let now = add_signed(edge - WORK, -(warm + cold) / 2);
            assert!(now > sim.now);
            let mut decided = pacer.clone();
            let _ = decided.decide(now, WORK);
            let plan = decided.plan.expect("a plan, held");
            assert_eq!(
                (plan.target_ns, plan.after_idle, plan.reserve_ns),
                (edge + t, true, cold),
                "plain, {late} ns late"
            );
            let at = pacer.glass_on(edge, floor);
            let (plan, _) = pacer.present_plan_of(now, WORK, at);
            assert_eq!(
                (plan.target_ns, plan.after_idle, plan.reserve_ns),
                (edge + t, true, cold),
                "present, {late} ns late"
            );
        }
    }

    /// F-710: at floor 0 with two drawables, a frame on the queue's last
    /// refresh (the previous target + 2 T) is not after idle when the
    /// grid's anchor came a nanosecond late (a presented time's jitter): it
    /// is planned there, led warm, not cold, as a plain frame and as a
    /// present deadline's. The edge holds an eighth of a refresh's
    /// tolerance; targets further past it stay after idle, led cold, as
    /// before: a fifth of a refresh (clearly off the edge's refresh) and
    /// about half (the adaptive panel's half-refresh steps).
    #[test]
    fn a_target_a_nanosecond_past_the_queue_is_not_after_idle() {
        let mut sim = Sim::gpu_end(PANEL, 0, 0, MS, 3_000 * US).with_drawables(1_100 * US);
        sim.run(200);
        let floor = sim.pacer.floor();
        assert_eq!((floor, PANEL.drawables()), (Some(0), 2));
        let t = sim.pacer.grid().period_ns();
        let last = sim.pacer.last_target_ns.expect("a frame");
        assert_eq!(sim.pacer.queue_ns(floor), 2 * t);
        let edge = last + 2 * t;
        let anchor = sim.pacer.grid().anchor_ns().expect("an anchor");
        assert_eq!(
            (last - anchor) % t,
            0,
            "the anchor on the targets' refreshes"
        );
        // A cold lead is held, no shorter than the warm one (F-508 C-2);
        // the warm one is planned from the GPU prediction. On this window
        // the two are the same length, so the idle rows tell themselves
        // apart by the held lead (F-710's first check, finding 6; F-508
        // council F3).
        let (warm, lead) = sim.pacer.lead_of(false);
        let (cold, cold_lead) = sim.pacer.lead_of(true);
        assert!(!lead.held && cold_lead.held);
        assert_eq!(cold, warm, "the held lead tells the rows apart");
        // The anchor `late` past the targets' refreshes: the grid's
        // targets move with it.
        for (late, idle) in [
            (1, false),
            (t / 8, false),
            (t / 8 + 1, true),
            (t / 5, true),
            (t / 2 - 1, true),
            (t / 2, true),
            (t / 2 + 1, true),
        ] {
            let mut pacer = sim.pacer.clone();
            pacer.grid.observe(anchor + late);
            let target = edge + late;
            // Deciding where the first refresh the frame can make is the
            // one on the edge.
            let now = add_signed(target - t / 2 - WORK, -warm);
            assert!(now > sim.now);
            let mut decided = pacer.clone();
            let _ = decided.decide(now, WORK);
            let plan = decided.plan.expect("a plan, held");
            assert_eq!(
                (
                    plan.target_ns,
                    plan.after_idle,
                    plan.reserve_ns,
                    plan.lead.held
                ),
                (target, idle, if idle { cold } else { warm }, idle),
                "plain, {late} ns late"
            );
            let at = pacer.glass_on(target, floor);
            let (plan, _) = pacer.present_plan_of(now, WORK, at);
            assert_eq!(
                (
                    plan.target_ns,
                    plan.after_idle,
                    plan.reserve_ns,
                    plan.lead.held
                ),
                (target, idle, if idle { cold } else { warm }, idle),
                "present, {late} ns late"
            );
        }
    }

    /// A presented time's jitter for frame `id`: up to 22 us either way,
    /// about the most the panel's run-2 traces show across floors (F-710
    /// report, finding 2), spread by a multiplicative hash of the id.
    fn presented_jitter(id: u64) -> i64 {
        let spread = id.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 40;
        i64::try_from(spread % 44_001).expect("small") - 22_000
    }

    /// F-710 report, minor 4: the after-idle edge's tolerance in closed
    /// loop. On the panel at floor 0, frames asked every other refresh
    /// land on the queue's last refresh (two drawables), where the edge
    /// is; each reading's presented time jitters ([`presented_jitter`]),
    /// so the grid's anchor moves a little between one frame's target and
    /// the next. No frame is led cold and the floor holds. On a path a
    /// refresh deeper the floor rises to it, and no frame before the rise
    /// is led cold or drops a skip. With the edge strict (no tolerance)
    /// about an eighth of the steady frames go cold and the rise drops
    /// skips; without the jitter a strict edge passes.
    #[test]
    fn jittered_readings_keep_the_queues_last_refresh_warm() {
        for deeper in [false, true] {
            let mut sim = Sim::gpu_end(PANEL, 0, 250 * US as i64, 600 * US, 3_000 * US);
            sim.jitter_of = Some(presented_jitter);
            sim.run(400);
            assert_eq!((sim.pacer.floor(), PANEL.drawables()), (Some(0), 2));
            let t = sim.period;
            let before = sim.pacer.counts();
            let (from, read_from) = (sim.starts.len(), sim.glasses.len());
            if deeper {
                sim.deadline += t;
            }
            for _ in 0..1_000 {
                sim.after_idle(t);
            }
            let counts = sim.pacer.counts();
            // The readings carry the jitter: off the Sim's lattice (the
            // display's period from `BASE`), never by more than 22 us.
            let offsets: Vec<i64> = sim.glasses[read_from..]
                .iter()
                .map(|&glass| {
                    let phase = (glass - BASE + t / 2) % t;
                    i64::try_from(phase).expect("small") - i64::try_from(t / 2).expect("small")
                })
                .collect();
            assert!(offsets.iter().all(|offset| offset.abs() <= 22_000));
            let off = offsets.iter().filter(|&&offset| offset != 0).count();
            assert!(off * 2 > offsets.len(), "{off} of {}", offsets.len());
            let gaps = sim.target_gaps(from);
            let floor_0 = sim.floors[from..]
                .iter()
                .take_while(|floor| **floor == Some(0))
                .count();
            let cold = sim.starts[from..from + floor_0]
                .iter()
                .filter(|start| start.lead_held)
                .count();
            assert_eq!(cold, 0, "deeper {deeper}: {floor_0} frames at floor 0");
            assert_eq!(
                counts.dropped_after_idle, before.dropped_after_idle,
                "deeper {deeper}"
            );
            if deeper {
                assert!(floor_0 < 100, "the floor rises: {floor_0} frames at 0");
                assert!(
                    sim.floors[from + floor_0..]
                        .iter()
                        .all(|floor| *floor == Some(1))
                );
            } else {
                assert_eq!(floor_0, 1_000, "the floor holds");
                assert!(gaps.iter().all(|&gap| gap == 2), "{gaps:?}");
            }
        }
    }

    /// F-710: the present solve walks up to the after-idle edge with its
    /// tolerance. On the DELL at floor 1 (three drawables), mid-slew from
    /// above, with the grid's anchor a nanosecond late, a deadline between
    /// the edge's glass and the next target's takes the edge's target, as
    /// on an exact grid.
    #[test]
    fn a_late_anchor_keeps_a_mid_slew_deadline_on_the_edge() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        let last = sim.pacer.last_target_ns.expect("a frame");
        let floor = sim.pacer.floor();
        assert_eq!((floor, DELL.drawables()), (Some(1), 3));
        let anchor = sim.pacer.grid().anchor_ns().expect("an anchor");
        assert_eq!((last - anchor) % t, 0);
        sim.pacer.grid.observe(anchor + 1);
        sim.pacer.glass.offset_ns = 3 * t;
        sim.pacer.glass.glass_ns = last + 3 * t;
        let edge = last + 4 * t + 1;
        let idle = last + 4 * t + t / 8;
        assert!(!sim.pacer.after_idle(idle) && sim.pacer.after_idle(idle + 1));
        let (on, past) = (
            sim.pacer.glass_on(edge, floor),
            sim.pacer.glass_on(edge + t, floor),
        );
        assert!(on > past, "the glass goes back across the edge");
        let at = past + (on - past) / 2;
        let (plan, _) = sim.pacer.present_plan_of(sim.now, WORK, at);
        assert_eq!((plan.target_ns, plan.after_idle), (edge, false));
    }

    /// F-710: at floor 0, a present deadline's skip of one refresh that
    /// drains onto the queue's last refresh, a nanosecond past it on a late
    /// anchor, is taken there: the frame is led warm, judged from, and the
    /// skip is not dropped as after idle.
    #[test]
    fn a_skip_onto_the_edge_on_a_late_anchor_is_taken() {
        let mut sim = Sim::gpu_end(PANEL, 0, 0, MS, 3_000 * US).with_drawables(1_100 * US);
        sim.run(200);
        let floor = sim.pacer.floor();
        assert_eq!(floor, Some(0));
        let t = sim.pacer.grid().period_ns();
        let last = sim.pacer.last_target_ns.expect("a frame");
        let anchor = sim.pacer.grid().anchor_ns().expect("an anchor");
        assert_eq!((last - anchor) % t, 0);
        let mut pacer = sim.pacer.clone();
        pacer.grid.observe(anchor + 1);
        pacer.skip_due = 1;
        let edge = last + 2 * t + 1;
        // A deadline the next target would make.
        let at = pacer.glass_on(last + t + 1, floor) - t / 3;
        let dropped = pacer.counts().dropped_after_idle;
        let start_ns = pacer
            .present_start(sim.now, WORK, at)
            .expect("a start")
            .max(sim.now);
        let PaceDecision::Start(start) = pacer.decide_for(start_ns, WORK, Some(at)) else {
            panic!("the frame starts at its start")
        };
        assert_eq!((start.target_ns, start.lead_held), (edge, false));
        assert_eq!(
            (pacer.counts().dropped_after_idle, pacer.skip_due),
            (dropped, 0)
        );
        assert_eq!(pacer.judge_from, Some(edge));
    }

    /// F-508 on F-710 (the F-710 gap check's findings 2 and 3): at floor 0
    /// with two drawables, on a grid whose anchor came `late` past the
    /// targets' refreshes, a skip of one counts the refreshes the frame's
    /// own target leaves empty after the newest started frame's (C-1), and
    /// the target it drains to is tested against the after-idle edge with
    /// F-710's tolerance, as a plain frame and as a present deadline's. A
    /// frame aimed at the next target moves onto the queue's last refresh;
    /// a frame already aimed there leaves the refresh before it empty and
    /// stays, with no repeat. A nanosecond or an eighth of a refresh late,
    /// that refresh is not after idle: the frame is led warm, the skip
    /// spent and judged from it. An eighth and a nanosecond late, it is:
    /// led as after idle (held) and the skip dropped. On this window the
    /// cold lead is the warm one, so the held lead is what tells the rows
    /// apart; the reach-back test carries a cold lead shorter than warm
    /// (F-508 council F3).
    #[test]
    fn a_skip_on_a_late_anchor_meets_the_edge_with_its_tolerance() {
        let mut sim = Sim::gpu_end(PANEL, 0, 0, MS, 3_000 * US).with_drawables(1_100 * US);
        sim.run(200);
        let floor = sim.pacer.floor();
        assert_eq!((floor, PANEL.drawables()), (Some(0), 2));
        let t = sim.pacer.grid().period_ns();
        let last = sim.pacer.last_target_ns.expect("a frame");
        let anchor = sim.pacer.grid().anchor_ns().expect("an anchor");
        assert_eq!((last - anchor) % t, 0);
        let (warm, lead) = sim.pacer.lead_of(false);
        let (cold, cold_lead) = sim.pacer.lead_of(true);
        assert!(!lead.held && cold_lead.held);
        assert_eq!(cold, warm, "the held lead tells the rows apart");
        for (late, idle) in [(1, false), (t / 8, false), (t / 8 + 1, true)] {
            let edge = last + 2 * t + late;
            for own in [last + t + late, edge] {
                for present in [false, true] {
                    let case = format!("{late} ns late, own +{}, present {present}", own - last);
                    let mut pacer = sim.pacer.clone();
                    pacer.grid.observe(anchor + late);
                    pacer.skip_due = 1;
                    // Deciding where the first refresh the frame can make is
                    // its own target.
                    let now = add_signed(own - t / 2 - WORK, -warm);
                    assert!(now > sim.now, "{case}");
                    let deadline = present.then(|| pacer.glass_on(own, floor) - t / 3);
                    let dropped = pacer.counts().dropped_after_idle;
                    let start = by_hand(&mut pacer, now, deadline);
                    assert_eq!(
                        (start.target_ns, start.lead_held, start.reserve_ns),
                        (edge, idle, warm),
                        "{case}"
                    );
                    let pending = pacer.pending.expect("started");
                    assert_eq!(pending.after_idle, idle, "{case}");
                    assert_eq!(
                        (pacer.counts().dropped_after_idle, pacer.skip_due),
                        (dropped + u64::from(idle), 0),
                        "{case}"
                    );
                    assert_eq!(pacer.judge_from, Some(edge), "{case}");
                }
            }
        }
    }

    /// F-446 (Neon, F-446 council): a skip due that moves a present
    /// deadline's frame past the after-idle edge (a floor of 0, so a skip
    /// of the drawables' count crosses it) leads it as after idle (no
    /// shorter than its warm lead, F-508 council C-2), in the solve the
    /// wait parks on: woken, the frame starts there, with
    /// the skip dropped as after idle (rule 4). Mid-slew from above, where
    /// the glass goes back across the edge, the target the skip drains to
    /// is searched again, so the glass still reaches the deadline (Neon,
    /// F-446 round 2).
    #[test]
    fn a_skip_past_the_after_idle_edge_is_solved_as_after_idle() {
        let t = DELL.period_ns;
        for slew in [false, true] {
            let mut sim = Sim::gpu_end(DELL, 0, 0, MS, 3_000 * US);
            sim.run(200);
            assert_eq!(sim.pacer.floor(), Some(0));
            assert!(sim.starts.last().expect("a frame").reserve_ns > COLD_START + signed_us(1_000));
            let newest = sim.pacer.last_target_ns.expect("a frame");
            let next = newest + t;
            let drawables = u64::from(DELL.drawables());
            let edge = newest + drawables * t;
            sim.pacer.skip_due = drawables;
            // The newest frame, still unread, lands late by the skip after
            // the skipped frame starts (held): it is still read as queued,
            // so the skip is not taken twice (Neon, F-446 round 2).
            let id = sim.frames - 1;
            let slot = sim.queue.iter().position(|&(_, of, _)| of == id);
            sim.queue
                .remove(slot.expect("the newest frame's reading out"));
            let floor = sim.pacer.floor();
            let (at, target) = if slew {
                sim.pacer.glass.offset_ns = 3 * t;
                sim.pacer.glass.glass_ns = newest + 3 * t;
                let at = sim.pacer.glass_on(edge + t, floor) + t / 3;
                assert!(sim.pacer.glass_on(edge, floor) >= at, "the glass goes back");
                (at, edge + 2 * t)
            } else {
                (sim.pacer.glass_on(next, floor) - t / 3, edge + t)
            };
            let dropped = sim.pacer.counts().dropped_after_idle;
            let waits = sim.present_waits;
            let start = present_frame(&mut sim, at);
            assert!(
                sim.present_waits - waits <= 1,
                "slew {slew}: woken to its start"
            );
            assert_eq!(start.target_ns, target, "slew {slew}");
            assert_eq!(sim.pacer.counts().dropped_after_idle, dropped + drawables);
            assert!(start.glass_ns >= at, "slew {slew}");
            let judged = sim.pacer.judge_from;
            let landed = Some(newest + drawables * t);
            let due = sim
                .queue
                .partition_point(|&(other, ..)| other <= start.target_ns);
            sim.queue.insert(due, (start.target_ns, id, landed));
            let readings = sim.readings.len();
            sim.deliver(start.target_ns);
            assert_eq!(sim.readings.len(), readings + 1, "its reading");
            let reading = sim.readings.last().expect("a reading");
            let late = i64::from(DELL.drawables());
            assert_eq!(
                (reading.late, reading.landing),
                (late, Landing::Off),
                "queued"
            );
            assert_eq!(sim.pacer.skip_due, 0, "no second skip");
            assert_eq!(judged, Some(start.target_ns), "judged from the frame");
        }
    }

    /// F-446 (Neon, F-446 council), F-508 council C-3 and Q1: a rise check
    /// due whose call at the ceiling is no longer on time for the target on
    /// the after-idle edge would move the frame past the edge, where its
    /// start drops the check (rule 4): a refresh for nothing. The solve
    /// keeps the frame's own target and lead, and its start leaves the check
    /// to the next frame, once ([`the_left_check_runs_or_goes`]); the wait
    /// parks on the start it wakes to, mid-slew from above too, where the
    /// glass goes back across the edge.
    #[test]
    fn a_present_deadlines_ceiling_past_the_after_idle_edge_leaves_the_check() {
        let t = DELL.period_ns;
        for slew in [false, true] {
            let mut sim = with_a_check();
            let floor = sim.pacer.floor();
            let newest = sim.pacer.last_target_ns.expect("a frame");
            let edge = newest + sim.pacer.queue_ns(floor);
            let (m, _) = sim.pacer.lead_of(false);
            let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
            // The edge's warm start: its call at the ceiling is past.
            let now = add_signed(edge - WORK, -m);
            assert!(
                now > sim.now
                    && ceiling - m > i64::try_from(PACE_MAX_SPIN_NS.max(WORK / 2)).expect("ns")
            );
            sim.deliver(now);
            assert!(sim.pacer.check.is_some_and(|check| !check.planned));
            let at = if slew {
                sim.pacer.glass.offset_ns = 4 * t;
                sim.pacer.glass.glass_ns = newest + 4 * t;
                let at = sim.pacer.glass_on(edge + t, floor) + t / 3;
                assert!(sim.pacer.glass_on(edge, floor) >= at, "the glass goes back");
                at
            } else {
                sim.pacer.glass_on(edge, floor)
            };
            let waits = sim.present_waits;
            let start = present_frame(&mut sim, at);
            assert!(
                sim.present_waits - waits <= 1,
                "slew {slew}: woken to its start"
            );
            assert_eq!(
                (start.target_ns, start.reserve_ns),
                (edge, m),
                "slew {slew}: its own target and lead"
            );
            assert!(start.glass_ns >= at, "slew {slew}");
            let pending = sim.pacer.pending.expect("started");
            assert!(
                !pending.after_idle && !pending.lead.is_check(),
                "slew {slew}"
            );
            the_left_check_runs_or_goes(&format!("slew {slew}"), &sim.pacer, start);
        }
    }

    /// F-508 (Fable R2-1, F-446 round 2): a plain frame whose skip moves it
    /// past the after-idle edge (a floor of 0, so a skip of the drawables'
    /// count crosses it) is a frame after idle, as a present deadline's
    /// frame is: led as after idle on that target, with the skip dropped as
    /// after idle (rule 4), and readings judged from it on. Its G-time
    /// predicted (3 ms), it is led no shorter than its warm lead, held, not
    /// at the 1.5 ms cold start, so it lands at the floor and asks no skip
    /// of the next frame (F-508 council C-2). A present deadline's frame
    /// there too.
    #[test]
    fn a_plain_frames_skip_past_the_after_idle_edge_is_led_as_after_idle() {
        skip_past_the_after_idle_edge_is_led_as_after_idle(false);
    }

    /// The present-deadline twin of
    /// `a_plain_frames_skip_past_the_after_idle_edge_is_led_as_after_idle`
    /// (F-508 council C-2).
    #[test]
    fn a_present_deadlines_skip_past_the_after_idle_edge_is_led_no_shorter_than_warm() {
        skip_past_the_after_idle_edge_is_led_as_after_idle(true);
    }

    /// A skip past the after-idle edge on a heavy window, for plain demand
    /// or a `present` deadline: led as after idle, no shorter than warm.
    fn skip_past_the_after_idle_edge_is_led_as_after_idle(present: bool) {
        let t = DELL.period_ns;
        let case = format!("present {present}");
        let mut sim = Sim::gpu_end(DELL, 0, 0, MS, 3_000 * US);
        sim.run(200);
        assert_eq!(sim.pacer.floor(), Some(0));
        let (warm, _) = sim.pacer.lead_of(false);
        assert!(warm > COLD_START + signed_us(1_000), "warm {warm}");
        let newest = sim.pacer.last_target_ns.expect("a frame");
        let next = newest + t;
        let drawables = u64::from(DELL.drawables());
        let edge = newest + drawables * t;
        assert_eq!(sim.pacer.plan_at_of(sim.now, WORK).target_ns, next);
        sim.pacer.skip_due = drawables;
        let dropped = sim.pacer.counts().dropped_after_idle;
        let start = if present {
            let at = sim.pacer.glass_on(next, sim.pacer.floor()) - t / 3;
            present_frame(&mut sim, at)
        } else {
            sim.run(1);
            *sim.starts.last().expect("a frame")
        };
        let id = sim.starts.len() - 1;
        assert_eq!(start.target_ns, edge + t, "{case}");
        assert!(
            sim.pacer.pending.is_some_and(|pending| pending.after_idle),
            "{case}"
        );
        assert_eq!(
            (start.reserve_ns, start.lead_held),
            (warm, true),
            "{case}: led as after idle, no shorter than warm"
        );
        assert_eq!(
            sim.pacer.lead_of(true).0,
            warm,
            "{case}: a cold lead no shorter than warm"
        );
        assert_eq!(
            sim.pacer.counts().dropped_after_idle,
            dropped + drawables,
            "{case}: the skip is dropped as after idle"
        );
        assert_eq!(sim.pacer.skip_due, 0, "{case}");
        assert_eq!(sim.pacer.judge_from, Some(start.target_ns), "{case}");
        // It and the next frame land at the floor: no skip follows.
        sim.run(1);
        sim.deliver(sim.now + 3 * t);
        let after = sim.starts[id + 1];
        assert_eq!(after.target_ns, start.target_ns + t, "{case}");
        assert_eq!(
            (sim.frame_glass[id], sim.frame_glass[id + 1]),
            (Some(start.target_ns), Some(after.target_ns)),
            "{case}: on the glass at the floor"
        );
        assert_eq!(sim.last_late(2), [0, 0], "{case}");
        assert_eq!(sim.pacer.skip_due, 0, "{case}: no follow-on skip");
    }

    /// F-508 (council C-1): a plain frame's skip is solved as a present
    /// deadline's: it aims at least that many refreshes past the next target
    /// after the newest started frame's, and the refreshes its own target
    /// leaves empty count as skipped. With two due, demand decided for the
    /// next target aims two later, decided a refresh late one later, and two
    /// or three late (on the after-idle edge) at its own target. In each the
    /// skip is spent, none of it dropped as after idle, and readings are
    /// judged from the frame on.
    #[test]
    fn a_plain_frames_skip_counts_the_refreshes_its_target_leaves_empty() {
        let t = DELL.period_ns;
        for (late, shift) in [(0, 2), (1, 1), (2, 0), (3, 0)] {
            let mut sim = dell(600 * US);
            sim.run(200);
            sim.deliver(sim.now + late * t);
            assert!(sim.pacer.skip_due == 0 && sim.pacer.check.is_none());
            let next = sim.pacer.last_target_ns.expect("a frame") + t;
            let own = sim.pacer.plan_at_of(sim.now, WORK).target_ns;
            assert_eq!(own, next + late * t, "late {late}");
            sim.pacer.skip_due = 2;
            let dropped = sim.pacer.counts().dropped_after_idle;
            sim.run(1);
            let start = sim.starts.last().expect("a frame");
            assert_eq!(start.target_ns, own + shift * t, "late {late}");
            assert_eq!(
                sim.pacer.counts().dropped_after_idle,
                dropped,
                "late {late}"
            );
            assert_eq!(sim.pacer.skip_due, 0, "late {late}");
            assert_eq!(sim.pacer.judge_from, Some(start.target_ns), "late {late}");
        }
    }

    /// F-508 (council C-1, round 2): a held plain plan's skip is solved again
    /// at each decide, counted to the nearest refresh and moved by whole
    /// ones. A reading that moves the grid's phase in the wait leaves the
    /// held target a fraction of a refresh off the drained one (the next
    /// target after the newest started frame's, on the moved grid, plus the
    /// skip): 0.4 T short of it, or exactly half a refresh, the plan does
    /// not move; 0.6 T short, it moves one refresh; and a real skip of j
    /// refreshes moves it j, with a phase move or without.
    #[test]
    fn a_held_plain_plans_skip_moves_by_whole_refreshes() {
        // (refreshes the held target leaves empty, the phase move and the
        // drained target's lead on the held one in tenths of a refresh, the
        // skip, the move in refreshes)
        for (late, phase, gap, skip, shift) in [
            (2_i64, 4_i64, 4_i64, 2_i64, 0_u64),
            (2, 5, 5, 2, 0),
            (1, -4, 6, 2, 1),
            (0, 0, 10, 1, 1),
            (0, 0, 20, 2, 2),
            (0, 4, 24, 2, 2),
            (0, -4, 16, 2, 2),
        ] {
            let case = format!("{gap}/10 T short, skip {skip}");
            assert_eq!(10 * (skip - late) + phase, gap, "{case}");
            let mut sim = dell(600 * US);
            sim.run(200);
            let t = sim.pacer.grid.period_ns();
            // The exact half, on the DELL's even period.
            assert!(phase != 5 || t == 6_057_708, "{case}: {t}");
            sim.deliver(sim.now + late.unsigned_abs() * t);
            assert!(sim.pacer.skip_due == 0 && sim.pacer.check.is_none());
            let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
                panic!("{case}: the plan waits for its start");
            };
            let held = sim.pacer.plan.expect("held");
            let newest = sim.pacer.last_target_ns.expect("a frame");
            assert_eq!(held.target_ns, newest + (1 + late.unsigned_abs()) * t);
            // The newest presented time, a refresh on and `phase` off it.
            let phase_ns = phase * i64::try_from(t).expect("ns") / 10;
            let anchor = sim.pacer.grid.anchor_ns().expect("anchored");
            sim.pacer.grid.observe(add_signed(anchor + t, phase_ns));
            assert_eq!(
                sim.pacer.grid.target_for(newest + t / 2 + 1),
                add_signed(newest + t, phase_ns),
                "{case}: the next target moved with the phase"
            );
            sim.pacer.skip_due = skip.unsigned_abs();
            let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
                panic!("{case}: the plan waits for its start");
            };
            let moved = sim.pacer.plan.expect("held");
            assert_eq!(
                moved.target_ns,
                held.target_ns + shift * t,
                "{case}: moved by whole refreshes"
            );
            assert_eq!(
                (moved.start_ns, moved.call_ns),
                (held.start_ns + shift * t, held.call_ns + shift * t),
                "{case}"
            );
            assert!(!moved.after_idle, "{case}");
        }
    }

    /// F-508 (council C-1): plain demand spaced exactly at the after-idle
    /// edge, (drawables + floor) refreshes apart (55 Hz on the DELL at a
    /// floor of 0, 41 Hz at 1; 40 Hz on the panel at 1, 30 Hz at 2), takes
    /// the confirming probe once: the probe's frame keeps its own target,
    /// whose empty refreshes count as skipped. It is never moved past the
    /// edge, led as after idle, its probe dropped and taken again a quarter
    /// second later: no frame leaves the stream's cadence.
    #[test]
    fn a_plain_stream_on_the_after_idle_edge_takes_the_confirming_probe_once() {
        for (name, display, depth) in [
            ("DELL", DELL, 0),
            ("DELL", DELL, 1),
            ("panel", PANEL, 1),
            ("panel", PANEL, 2),
        ] {
            let t = display.period_ns;
            let case = format!("{name} floor {depth}");
            let mut sim = Sim::new(display, depth, 250 * US as i64, 600 * US);
            sim.stop = Some(|pacer| pacer.confirm_at.is_some());
            sim.run(100);
            assert!(sim.stopped, "{case}: the startup probes ran");
            sim.stop = None;
            sim.stopped = false;
            let queue = u64::from(display.drawables()) + depth;
            // Asked so that each frame's plan aims `queue` refreshes past
            // the previous target: on the edge.
            let gap = (queue - 1) * t + t / 2 - WORK;
            // From the stream's first frame: the startup stopped at a
            // reading, not at a start.
            let from = sim.starts.len();
            let before = sim.pacer.counts();
            for _ in 0..100 {
                sim.after_idle(gap);
            }
            let counts = sim.pacer.counts();
            let gaps = sim.target_gaps(from);
            assert_eq!(sim.pacer.floor(), Some(depth as i64), "{case}");
            assert!(gaps.iter().all(|&gap| gap == queue), "{case}: {gaps:?}");
            assert_eq!(
                counts.probes,
                before.probes + 1,
                "{case}: the confirm, once: {counts:?}"
            );
            assert_eq!(
                counts.dropped_after_idle, before.dropped_after_idle,
                "{case}: {counts:?}"
            );
            assert!(sim.pacer.confirm_at.is_none(), "{case}: confirmed");
        }
    }

    /// F-508, council C-3 and Q1: a plain frame with a rise check due, whose
    /// call at the ceiling is no longer on time for its target on the
    /// after-idle edge, is not moved past the edge, where its start would
    /// drop the check (rule 4) a refresh later for nothing: it keeps its own
    /// target and lead, and its start leaves the check to the next frame,
    /// once, as a present deadline's does
    /// ([`the_left_check_runs_or_goes`]). On the call-lead plan, and on the
    /// GPU-end plan, whose warm lead (E + g_hat, a light window's) is not
    /// its cold one (council T-F4).
    #[test]
    fn a_plain_frames_ceiling_past_the_after_idle_edge_leaves_the_check() {
        ceiling_past_the_after_idle_edge_leaves_the_check("call", &mut with_a_check());
    }

    /// `a_plain_frames_ceiling_past_the_after_idle_edge_leaves_the_check` on
    /// the GPU-end plan, whose warm lead is not its cold one (council T-F4).
    #[test]
    fn a_plain_frames_ceiling_past_the_after_idle_edge_leaves_the_check_on_the_gpu_end() {
        let gpu_end = Sim::gpu_end(DELL, 1, 250 * US as i64, 600 * US, 300 * US);
        ceiling_past_the_after_idle_edge_leaves_the_check("GPU end", &mut with_a_check_on(gpu_end));
    }

    /// A plain frame's ceiling past the after-idle edge, on `sim` (`name`
    /// its plan): it keeps its own target and lead, and leaves the check to
    /// the next frame, once.
    fn ceiling_past_the_after_idle_edge_leaves_the_check(name: &str, sim: &mut Sim) {
        let floor = sim.pacer.floor();
        let newest = sim.pacer.last_target_ns.expect("a frame");
        let edge = newest + sim.pacer.queue_ns(floor);
        let (m, _) = sim.pacer.lead_of(false);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        // The edge's warm start: its call at the ceiling is past.
        let now = add_signed(edge - WORK, -m);
        assert!(
            now > sim.now
                && ceiling - m > i64::try_from(PACE_MAX_SPIN_NS.max(WORK / 2)).expect("ns"),
            "{name}"
        );
        sim.deliver(now);
        sim.now = now;
        // A plan made at `now`, for the edge's own target, with no skip
        // due: the ceiling alone would move it.
        sim.pacer.plan = None;
        sim.pacer.skip_due = 0;
        sim.pacer.probe_due = None;
        assert!(
            sim.pacer.check.is_some_and(|check| !check.planned),
            "{name}"
        );
        assert_eq!(sim.pacer.plan_at_of(now, WORK).target_ns, edge, "{name}");
        if sim.pacer.plan_kind == PacePlan::GpuEnd {
            assert_ne!(sim.pacer.lead_of(true).0, m, "{name}: cold is not warm");
        }
        let start = start_by_hand(sim);
        assert_eq!(
            (start.target_ns, start.reserve_ns),
            (edge, m),
            "{name}: its own target and lead"
        );
        let pending = sim.pacer.pending.expect("started");
        assert!(!pending.after_idle && !pending.lead.is_check(), "{name}");
        the_left_check_runs_or_goes(name, &sim.pacer, start);
    }

    /// After a frame on target `start` left its rise check at the after-idle
    /// edge (F-508 council Q1): the check waits, not planned, marked left.
    /// The next frame decided on time is the check's frame, called at the
    /// ceiling on the next target; the next one decided at the warm start of
    /// the new edge, whose ceiling crosses again, keeps its own target and
    /// lead, and drops the check: a stale check never stays due.
    fn the_left_check_runs_or_goes(name: &str, pacer: &Pacer, start: PaceStart) {
        assert!(
            pacer
                .check
                .is_some_and(|check| !check.planned && check.left),
            "{name}: left to the next frame"
        );
        let t = pacer.grid().period_ns();
        let ceiling = pacer.reserve().ceiling_ns().expect("a ceiling");
        let (m, _) = pacer.lead_of(false);
        let mut called = pacer.clone();
        if called.pending.is_some_and(|pending| !pending.called) {
            called.on_present_called(
                u64::MAX - 1,
                start.call_ns - 100 * US,
                start.call_ns + 20 * US,
            );
        }
        let floor = called.floor();
        let edge = start.target_ns + called.queue_ns(floor);
        for present in [false, true] {
            let name = format!("{name}, then present {present}");
            let mut on_time = called.clone();
            let deadline = present.then(|| called.glass_on(start.target_ns + t, floor) - t / 3);
            let next = by_hand(&mut on_time, start.call_ns + 20 * US, deadline);
            assert_eq!(
                (next.target_ns, next.reserve_ns),
                (start.target_ns + t, ceiling),
                "{name}: on time, the check's frame"
            );
            assert!(
                on_time.check.is_some_and(|check| check.planned),
                "{name}: on time, planned"
            );
            let mut again = called.clone();
            let now = add_signed(edge - WORK, -m);
            assert_eq!(again.plan_at_of(now, WORK).target_ns, edge, "{name}");
            let deadline = present.then(|| called.glass_on(edge, floor) - t / 3);
            let next = by_hand(&mut again, now, deadline);
            assert_eq!(
                (next.target_ns, next.reserve_ns),
                (edge, m),
                "{name}: crossing again, its own target and lead"
            );
            let pending = again.pending.expect("started");
            assert!(!pending.after_idle && !pending.lead.is_check(), "{name}");
            assert!(again.check.is_none(), "{name}: crossing again, dropped");
            // Neither leaving it once nor calling its frame drops it.
            #[cfg(feature = "metrics")]
            assert_eq!(
                [&called, &on_time, &again].map(|pacer| pacer.counts().rise_checks_dropped),
                [0, 0, 1],
                "{name}"
            );
        }
    }

    /// F-710 r2-1, F-508 council Q1: on the panel at floor 0 (two
    /// drawables: the after-idle edge two refreshes on), with the grid's
    /// anchor late by up to the edge's tolerance, a frame on the edge with a
    /// rise check due, decided at its warm start so its call at the ceiling
    /// is past, keeps its own target and lead and leaves the check to the
    /// next frame ([`the_left_check_runs_or_goes`]); an anchor later still
    /// makes the frame after idle, which drops the check. Plain and present
    /// deadline.
    #[test]
    fn a_ceiling_past_the_edge_on_a_late_anchor_leaves_the_check_on_the_panel() {
        let sim = with_a_check_on(Sim::new(PANEL, 0, 250 * US as i64, 600 * US));
        let floor = sim.pacer.floor();
        assert_eq!((floor, PANEL.drawables()), (Some(0), 2));
        let t = sim.pacer.grid().period_ns();
        let last = sim.pacer.last_target_ns.expect("a frame");
        let anchor = sim.pacer.grid().anchor_ns().expect("an anchor");
        assert_eq!((last - anchor) % t, 0);
        assert_eq!(sim.pacer.queue_ns(floor), 2 * t);
        let (m, _) = sim.pacer.lead_of(false);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let tolerance = i64::try_from(PACE_MAX_SPIN_NS.max(WORK / 2)).expect("ns");
        assert!(ceiling - m > tolerance, "the ceiling's call is past");
        for (late, idle) in [(1, false), (t / 8, false), (t / 8 + 1, true)] {
            for present in [false, true] {
                let case = format!("panel, {late} ns late, present {present}");
                let mut pacer = sim.pacer.clone();
                pacer.grid.observe(anchor + late);
                pacer.plan = None;
                pacer.skip_due = 0;
                pacer.probe_due = None;
                assert!(pacer.check.is_some_and(|check| !check.planned), "{case}");
                let target = last + 2 * t + late;
                let now = add_signed(target - WORK, -m);
                assert!(now > sim.now, "{case}");
                assert_eq!(pacer.plan_at_of(now, WORK).target_ns, target, "{case}");
                let deadline = present.then(|| pacer.glass_on(target, floor) - t / 3);
                let start = by_hand(&mut pacer, now, deadline);
                assert_eq!(start.target_ns, target, "{case}");
                let pending = pacer.pending.expect("started");
                assert_eq!(
                    (pending.after_idle, pending.lead.is_check()),
                    (idle, false),
                    "{case}"
                );
                if idle {
                    assert!(pacer.check.is_none(), "{case}: dropped after idle");
                } else {
                    assert_eq!(start.reserve_ns, m, "{case}: its own lead");
                    the_left_check_runs_or_goes(&case, &pacer, start);
                }
            }
        }
    }

    /// F-508 (council T-F3): a plain frame with a rise check due, whose call
    /// at the ceiling is no longer on time for its target a refresh before
    /// the after-idle edge, moves onto the edge, which is not after idle:
    /// it is the check's frame there, called at the ceiling.
    #[test]
    fn a_plain_frames_ceiling_onto_the_after_idle_edge_is_the_checks_frame() {
        let t = DELL.period_ns;
        let mut sim = with_a_check();
        let floor = sim.pacer.floor();
        let newest = sim.pacer.last_target_ns.expect("a frame");
        let edge = newest + sim.pacer.queue_ns(floor);
        assert!(!sim.pacer.after_idle(edge) && sim.pacer.after_idle(edge + t));
        let (m, _) = sim.pacer.lead_of(false);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        // The warm start of the target before the edge: its call at the
        // ceiling is past.
        let now = add_signed(edge - t - WORK, -m);
        assert!(
            now > sim.now
                && ceiling - m > i64::try_from(PACE_MAX_SPIN_NS.max(WORK / 2)).expect("ns")
        );
        sim.deliver(now);
        sim.now = now;
        sim.pacer.plan = None;
        sim.pacer.skip_due = 0;
        sim.pacer.probe_due = None;
        assert!(sim.pacer.check.is_some_and(|check| !check.planned));
        assert_eq!(sim.pacer.plan_at_of(now, WORK).target_ns, edge - t);
        let start = start_by_hand(&mut sim);
        assert_eq!((start.target_ns, start.reserve_ns), (edge, ceiling));
        assert!(start.lead_held);
        let pending = sim.pacer.pending.expect("started");
        assert!(!pending.after_idle && pending.lead.is_check());
        assert!(sim.pacer.check.is_some_and(|check| check.planned));
    }

    /// F-508 on F-710 (F-710's first check, finding 5a): with a rise check
    /// due, a frame aimed at the queue's last refresh on a grid whose
    /// anchor came `late`, its call at the ceiling on time, meets the
    /// after-idle edge with F-710's tolerance at the ceiling rule, as a
    /// plain frame and as a present deadline's. A nanosecond or an eighth
    /// of a refresh late it is the check's frame there, called at the
    /// ceiling, and its start keeps the check; an eighth and a nanosecond
    /// late it is after idle, led off the ceiling, and its start drops the
    /// check.
    #[test]
    fn a_check_on_the_edge_on_a_late_anchor_meets_the_edges_tolerance() {
        let t = DELL.period_ns;
        let sim = with_a_check();
        let floor = sim.pacer.floor();
        let last = sim.pacer.last_target_ns.expect("a frame");
        let anchor = sim.pacer.grid().anchor_ns().expect("an anchor");
        assert_eq!((last - anchor) % t, 0);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        for (late, idle) in [(1, false), (t / 8, false), (t / 8 + 1, true)] {
            for present in [false, true] {
                let case = format!("{late} ns late, present {present}");
                let mut pacer = sim.pacer.clone();
                pacer.grid.observe(anchor + late);
                pacer.plan = None;
                pacer.skip_due = 0;
                pacer.probe_due = None;
                assert!(pacer.check.is_some_and(|check| !check.planned));
                let target = last + pacer.queue_ns(floor) + late;
                // A tenth of a millisecond before the ceiling's call less
                // the work: on time for it.
                let now = add_signed(target, -ceiling) - WORK - 100 * US;
                assert!(now > sim.now, "{case}");
                assert_eq!(pacer.plan_at_of(now, WORK).target_ns, target, "{case}");
                let deadline = present.then(|| pacer.glass_on(target, floor) - t / 3);
                let start = by_hand(&mut pacer, now, deadline);
                assert_eq!(start.target_ns, target, "{case}");
                assert_eq!(start.reserve_ns == ceiling, !idle, "{case}: {start:?}");
                let pending = pacer.pending.expect("started");
                assert_eq!(
                    (pending.after_idle, pending.lead.is_check()),
                    (idle, !idle),
                    "{case}"
                );
                assert_eq!(
                    pacer.check.map(|check| check.planned),
                    (!idle).then_some(true),
                    "{case}: the check kept by its frame, or dropped"
                );
            }
        }
    }

    /// F-508 (Fable round 2, F1): a held plan that kept its own target on
    /// the after-idle edge, its ceiling call late for the work estimate it
    /// was planned with, is solved again at each decide: decided again with
    /// a shorter estimate, for which that call is on time, it is the check's
    /// frame there, called at the ceiling, and its start keeps the check,
    /// also one an earlier frame left (F-508 council Q1: the held plan's
    /// leave is solved away, not carried onto the check's frame).
    #[test]
    fn a_held_plans_check_drop_is_solved_again_at_each_decide() {
        for left in [false, true] {
            held_plans_check_drop_is_solved_again_at_each_decide(left);
        }
    }

    /// `a_held_plans_check_drop_is_solved_again_at_each_decide`, the check
    /// `left` by an earlier frame or not.
    fn held_plans_check_drop_is_solved_again_at_each_decide(left: bool) {
        let mut sim = with_a_check();
        let floor = sim.pacer.floor();
        let newest = sim.pacer.last_target_ns.expect("a frame");
        let edge = newest + sim.pacer.queue_ns(floor);
        let (m, _) = sim.pacer.lead_of(false);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let short = WORK / 5;
        // 0.3 ms before the edge's call at the ceiling: late for it with a
        // 1 ms build (half of it the tolerance), on time with a 0.2 ms one.
        let call = add_signed(edge, -ceiling);
        let now = call - 300 * US;
        assert!(now > sim.now && ceiling > m + i64::try_from(WORK).expect("ns"));
        sim.deliver(now);
        sim.now = now;
        sim.pacer.plan = None;
        sim.pacer.skip_due = 0;
        sim.pacer.probe_due = None;
        assert!(sim.pacer.check.is_some_and(|check| !check.planned));
        sim.pacer.check.as_mut().expect("a check").left = left;
        let PaceDecision::WaitUntil(_) = sim.pacer.decide(now, WORK) else {
            panic!("the plan waits for its start");
        };
        let held = sim.pacer.plan.expect("held");
        assert_eq!((held.target_ns, held.reserve_ns), (edge, m), "its own");
        assert!(!held.lead.is_check());
        let PaceDecision::WaitUntil(at) = sim.pacer.decide(now, short) else {
            panic!("the check's frame waits for its start");
        };
        let checked = sim.pacer.plan.expect("held");
        assert_eq!((checked.target_ns, checked.reserve_ns), (edge, ceiling));
        assert!(checked.lead.is_check());
        let PaceDecision::Start(start) = sim.pacer.decide(at, short) else {
            panic!("the check's frame starts");
        };
        assert_eq!((start.target_ns, start.reserve_ns), (edge, ceiling));
        assert!(
            sim.pacer
                .pending
                .is_some_and(|pending| pending.lead.is_check())
        );
        assert!(
            sim.pacer.check.is_some_and(|check| check.planned),
            "left {left}: the check is kept"
        );
    }

    /// F-508 (round 2, Fable FB-4): a held plan led as after idle, one
    /// refresh past the edge, whose wait reads a floor rise that moves the
    /// edge out onto its target, with a rise check due (set by hand, as the
    /// rise's readings at the new floor would arm it). The plan is held as
    /// it was solved: its after-idle flag stands, so it is not the check's
    /// frame. It starts on its own target and lead, and its start drops the
    /// check (rule 4), where a frame called at the ceiling would be called
    /// early for a check its start drops.
    #[test]
    fn a_held_after_idle_plan_a_floor_rise_puts_on_the_edge_keeps_its_lead() {
        let t = DELL.period_ns;
        let mut sim = with_a_check();
        assert_eq!(sim.pacer.plan_kind, PacePlan::Call);
        let floor = sim.pacer.floor().expect("a floor");
        let newest = sim.pacer.last_target_ns.expect("a frame");
        let edge = newest + sim.pacer.queue_ns(Some(floor));
        let (m, _) = sim.pacer.lead_of(false);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        assert!(ceiling > m, "the ceiling call is the earlier");
        // Just past the edge's warm start: the first target it reaches is a
        // refresh past the edge, whose call at the ceiling is still ahead.
        let now = add_signed(edge - WORK, -m) + US;
        assert!(now > sim.now);
        sim.now = now;
        sim.pacer.plan = None;
        sim.pacer.skip_due = 0;
        sim.pacer.probe_due = None;
        let PaceDecision::WaitUntil(start_ns) = sim.pacer.decide(now, WORK) else {
            panic!("the plan waits for its start");
        };
        let held = sim.pacer.plan.expect("held");
        assert_eq!(held.target_ns, edge + t);
        assert!(held.after_idle && !held.lead.is_check());
        assert_eq!(held.reserve_ns, m);
        // The oldest frame in flight, read in the wait a refresh deeper as
        // the window's readings at the floor age out: the floor rises, and
        // the edge moves out onto the held target.
        let (_, id, glass) = sim.queue.pop_front().expect("a frame in flight");
        let presented = glass.expect("its glass") + t;
        sim.pacer.window.clear();
        sim.pacer.window.push(presented - FLOOR_SPAN_NS - MS, floor);
        sim.pacer.window.push(presented - 10 * MS, floor + 1);
        let reading = sim
            .pacer
            .on_reading(id, Some(presented))
            .expect("a reading");
        assert_eq!(reading.floor, floor + 1);
        assert_eq!(
            newest + sim.pacer.queue_ns(sim.pacer.floor()),
            held.target_ns,
            "the held target is on the new edge"
        );
        sim.pacer.check = Some(RiseCheck {
            level: floor + 2,
            step_from_ns: None,
            floor: floor + 1,
            planned: false,
            left: false,
        });
        assert!(start_ns > now);
        let start = start_by_hand(&mut sim);
        assert_eq!(
            (start.target_ns, start.reserve_ns),
            (held.target_ns, m),
            "its own target and lead, not the ceiling"
        );
        let pending = sim.pacer.pending.expect("started");
        assert!(!pending.lead.is_check());
        assert!(sim.pacer.check.is_none(), "the check is dropped");
    }

    /// F-509 (Fable F7, F-446): a plain plan held with a skip due, which a
    /// present deadline then replaces (an `Either` the loop decided plain
    /// until a reading moved the deadline's solve below its start, or
    /// ordinary demand that leaves a present deadline alone), leaves the
    /// skip due: the plan's wait takes nothing, and the deadline's frame
    /// takes the skip whole and is judged from on.
    #[test]
    fn a_held_plain_plan_a_present_deadline_replaces_leaves_its_skip_due() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        let first = first_feasible(&sim);
        sim.pacer.skip_due = 2;
        let judged = sim.pacer.judge_from;
        let PaceDecision::WaitUntil(start_ns) = sim.pacer.decide(sim.now, WORK) else {
            panic!("the plain plan waits for its start");
        };
        let held = sim.pacer.plan.expect("held");
        assert_eq!((held.target_ns, held.start_ns), (first + 2 * t, start_ns));
        assert_eq!(
            (sim.pacer.skip_due, sim.pacer.judge_from),
            (2, judged),
            "the plan's wait takes nothing"
        );
        // The same plan at the next decide: no second shift.
        assert_eq!(
            sim.pacer.decide(sim.now, WORK),
            PaceDecision::WaitUntil(start_ns)
        );
        // A deadline the first target reaches: its frame aims two later.
        let at = sim.pacer.glass_on(first, sim.pacer.floor()) - t / 3;
        let start = present_frame(&mut sim, at);
        assert_eq!(start.target_ns, first + 2 * t, "the skip whole");
        assert_eq!(sim.pacer.skip_due, 0);
        assert_eq!(sim.pacer.judge_from, Some(start.target_ns));
    }

    /// F-509: a plain plan held for its skip and woken late is planned
    /// again from the wake, on the first target it can make, which lies
    /// past the one its skip aimed at, so the drain stands: the skip is
    /// not shifted in again, and that frame takes it, once.
    #[test]
    fn a_held_plain_plans_skip_is_taken_once_by_its_late_replan() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        let first = first_feasible(&sim);
        sim.pacer.skip_due = 2;
        let counts = sim.pacer.counts();
        let PaceDecision::WaitUntil(start_ns) = sim.pacer.decide(sim.now, WORK) else {
            panic!("the plain plan waits for its start");
        };
        // Woken half a refresh late: planned again from the wake, on the
        // next target, it waits for its new start, and the next decide
        // holds it.
        sim.now = start_ns + t / 2;
        let again = sim.pacer.plan_at_of(sim.now, WORK).target_ns;
        assert!(again > first + 2 * t, "past the skip's target");
        assert!(matches!(
            sim.pacer.clone().decide(sim.now, WORK),
            PaceDecision::WaitUntil(_)
        ));
        let start = start_by_hand(&mut sim);
        assert_eq!(start.target_ns, again, "no second shift");
        assert_eq!(sim.pacer.counts().replans, counts.replans + 1);
        assert_eq!(
            sim.pacer.counts().dropped_after_idle,
            counts.dropped_after_idle
        );
        assert_eq!(sim.pacer.skip_due, 0);
        assert_eq!(sim.pacer.judge_from, Some(start.target_ns));

        // A skip read in a replan's wait that moves it past the after-idle
        // edge (a floor of 0, so a skip of the drawables' count crosses it)
        // leads it there as after idle, still planned again: woken late
        // again, it starts at once (council T-F6).
        let mut sim = Sim::new(DELL, 0, 250 * US as i64, 600 * US);
        sim.run(200);
        assert_eq!((sim.pacer.floor(), sim.pacer.skip_due), (Some(0), 0));
        let newest = sim.pacer.last_target_ns.expect("a frame");
        let PaceDecision::WaitUntil(start_ns) = sim.pacer.decide(sim.now, WORK) else {
            panic!("the plain plan waits for its start");
        };
        let replans = sim.pacer.counts().replans;
        sim.now = start_ns + t / 2;
        let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
            panic!("planned again, it waits for its new start");
        };
        assert!(
            sim.pacer
                .plan
                .is_some_and(|plan| plan.replanned && !plan.after_idle)
        );
        sim.pacer.skip_due = u64::from(DELL.drawables());
        let PaceDecision::WaitUntil(moved_ns) = sim.pacer.decide(sim.now, WORK) else {
            panic!("moved, it waits for its start");
        };
        let moved = sim.pacer.plan.expect("held");
        assert!(moved.after_idle && moved.replanned, "{moved:?}");
        assert!(moved.target_ns > newest + sim.pacer.queue_ns(Some(0)));
        sim.now = moved_ns + t / 2;
        assert!(
            matches!(sim.pacer.decide(sim.now, WORK), PaceDecision::Start(_)),
            "planned again, it starts at once"
        );
        assert_eq!(sim.pacer.counts().replans, replans + 2);
    }

    /// F-508: a skip that comes due while a plain plan waits (a reading
    /// judged in its wait) shifts the held plan at the next decide; past
    /// the after-idle edge it is led there as after idle (no shorter than
    /// its warm lead, council C-2) and the skip is dropped as after idle,
    /// as for a plan made with the skip already due.
    #[test]
    fn a_held_plain_plans_late_skip_past_the_after_idle_edge_is_led_as_after_idle() {
        let t = DELL.period_ns;
        let mut sim = Sim::gpu_end(DELL, 0, 0, MS, 3_000 * US);
        sim.run(200);
        assert_eq!(sim.pacer.floor(), Some(0));
        let newest = sim.pacer.last_target_ns.expect("a frame");
        let drawables = u64::from(DELL.drawables());
        let edge = newest + drawables * t;
        assert_eq!(sim.pacer.skip_due, 0);
        let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
            panic!("the plain plan waits for its start");
        };
        let held = sim.pacer.plan.expect("held");
        assert!(!held.after_idle);
        assert_eq!(held.target_ns, newest + t);
        assert!(held.reserve_ns > COLD_START + signed_us(1_000), "led warm");
        sim.pacer.skip_due = drawables;
        let dropped = sim.pacer.counts().dropped_after_idle;
        let start = start_by_hand(&mut sim);
        assert_eq!(start.target_ns, edge + t);
        assert!(sim.pacer.pending.is_some_and(|pending| pending.after_idle));
        assert_eq!(
            (start.reserve_ns, start.lead_held),
            (held.reserve_ns, true),
            "led as after idle, no shorter than warm"
        );
        assert_eq!(
            sim.pacer.counts().dropped_after_idle,
            dropped + drawables,
            "the skip is dropped as after idle"
        );
        assert_eq!(sim.pacer.skip_due, 0);
        assert_eq!(sim.pacer.judge_from, Some(start.target_ns));
    }

    /// F-508, council C-3 and Q1: a plain plan at the ceiling for a rise
    /// check, woken so late that its plan from the wake aims at the
    /// after-idle edge's target, whose call at the ceiling is past: the
    /// replan keeps that target and its own lead, not moved past the edge,
    /// where its start would drop the check a refresh later for nothing;
    /// its start leaves the check to the next frame, once
    /// ([`the_left_check_runs_or_goes`]).
    #[test]
    fn a_late_replans_ceiling_past_the_after_idle_edge_leaves_the_check() {
        let mut sim = with_a_check();
        sim.pacer.plan = None;
        sim.pacer.skip_due = 0;
        sim.pacer.probe_due = None;
        let PaceDecision::WaitUntil(_) = sim.pacer.decide(sim.now, WORK) else {
            panic!("the check's plan waits for its start");
        };
        let held = sim.pacer.plan.expect("held");
        assert!(held.lead.is_check(), "at the ceiling");
        let floor = sim.pacer.floor();
        let newest = sim.pacer.last_target_ns.expect("a frame");
        let edge = newest + sim.pacer.queue_ns(floor);
        let (m, _) = sim.pacer.lead_of(false);
        let ceiling = sim.pacer.reserve().ceiling_ns().expect("a ceiling");
        let tolerance = (WORK / 2).max(PACE_MAX_SPIN_NS);
        // Woken at the edge's warm start: past the held plan's start, and
        // the edge's call at the ceiling is past too.
        let now = add_signed(edge - WORK, -m);
        assert!(
            now > held.start_ns + tolerance && ceiling - m > i64::try_from(tolerance).expect("ns")
        );
        sim.deliver(now);
        sim.now = now;
        assert_eq!(sim.pacer.floor(), floor);
        assert!(sim.pacer.check.is_some_and(|check| !check.planned));
        assert_eq!(sim.pacer.plan_at_of(now, WORK).target_ns, edge);
        let replans = sim.pacer.counts().replans;
        let start = start_by_hand(&mut sim);
        assert_eq!(sim.pacer.counts().replans, replans + 1, "planned again");
        assert_eq!(
            (start.target_ns, start.reserve_ns),
            (edge, m),
            "its own target and lead"
        );
        let pending = sim.pacer.pending.expect("started");
        assert!(!pending.after_idle && !pending.lead.is_check());
        the_left_check_runs_or_goes("late replan", &sim.pacer, start);
    }

    /// F-509: while a held plain plan waits with its skip due, the skip
    /// stays due, so a reading in the wait is read as queued, as it was
    /// when the plan took the skip: it lands off and moves no rise, skip,
    /// judging or reserve, and the plan stands.
    #[test]
    fn a_reading_in_a_held_plain_plans_wait_is_read_as_queued() {
        let mut sim = dell(600 * US);
        sim.run(200);
        sim.pacer.skip_due = 2;
        let judged = sim.pacer.judge_from;
        let PaceDecision::WaitUntil(start_ns) = sim.pacer.decide(sim.now, WORK) else {
            panic!("the plain plan waits for its start");
        };
        let &(due, _, _) = sim.queue.front().expect("a frame in flight");
        assert!(due < start_ns, "read in the wait");
        let (m, _) = sim.pacer.lead_of(false);
        let rise = (sim.pacer.rise, sim.pacer.rise_readings);
        let readings = sim.readings.len();
        sim.deliver(due);
        assert!(sim.readings.len() > readings, "read");
        assert!(
            sim.readings[readings..]
                .iter()
                .all(|reading| reading.landing == Landing::Off),
            "read as queued"
        );
        assert_eq!(
            (sim.pacer.skip_due, sim.pacer.judge_from),
            (2, judged),
            "the skip stays due"
        );
        assert_eq!((sim.pacer.rise, sim.pacer.rise_readings), rise);
        assert_eq!(sim.pacer.lead_of(false).0, m);
        assert_eq!(
            sim.pacer.decide(sim.now, WORK),
            PaceDecision::WaitUntil(start_ns),
            "the plan stands"
        );
    }

    /// F-509, the rule it changes: a probe counts as run when its frame
    /// starts, not when it is planned. A floor change read in a probe
    /// plan's wait (here a rise to 2, above the grid's lowest, read on an
    /// in-flight frame's reading) keeps the probe due, and the probe's
    /// frame, started at the new floor, marks it probed: its own reading
    /// there leaves m's descent free. The change no longer takes the probe
    /// back, as for a present deadline (F-508 council T-F1). The change
    /// restarts the ladder (F-758), so the probe is the new floor's first:
    /// a probe one rung up the old floor's ladder leaves the new one a rung
    /// up, not done.
    #[test]
    fn a_floor_change_in_a_probe_plans_wait_keeps_the_probe() {
        let t = DELL.period_ns;
        let mut sim = dell(600 * US);
        sim.run(200);
        assert_eq!((sim.pacer.base, sim.pacer.floor()), (Some(1), Some(1)));
        sim.pacer.skip_due = 1;
        sim.pacer.probe_due = Some(ProbeKind::Ladder);
        sim.pacer.floor_probed = false;
        sim.pacer.probe_gap_ns = 2 * PROBE_FIRST_GAP_NS;
        let PaceDecision::WaitUntil(start_ns) = sim.pacer.decide(sim.now, WORK) else {
            panic!("the probe's plan waits for its start");
        };
        assert!(!sim.pacer.plan.expect("held").after_idle);
        // The oldest frame in flight, read in the wait a refresh deeper as
        // the window's readings at the floor age out: the floor rises.
        let (due, id, glass) = sim.queue.pop_front().expect("a frame in flight");
        assert!(due < start_ns, "read in the wait");
        let presented = glass.expect("its glass") + t;
        sim.pacer.window.clear();
        sim.pacer.window.push(presented - FLOOR_SPAN_NS - MS, 1);
        sim.pacer.window.push(presented - 10 * MS, 2);
        let changes = sim.pacer.counts().floor_changes;
        sim.now = due;
        let reading = sim
            .pacer
            .on_reading(id, Some(presented))
            .expect("a reading");
        assert_eq!((reading.late, reading.floor), (2, 2));
        assert_eq!(sim.pacer.counts().floor_changes, changes + 1);
        assert!(
            sim.pacer.probe_due == Some(ProbeKind::Ladder) && !sim.pacer.floor_probed,
            "the probe stays due"
        );
        assert_eq!(
            sim.pacer.probe_gap_ns, PROBE_FIRST_GAP_NS,
            "the ladder restarted"
        );
        let start = start_by_hand(&mut sim);
        assert!(sim.pacer.floor_probed, "the probe ran, at the new floor");
        assert_eq!(sim.pacer.probe_due, None);
        assert_eq!(
            sim.pacer.probe_gap_ns,
            2 * PROBE_FIRST_GAP_NS,
            "the new floor's first rung"
        );
        // Its own reading, at the new floor: the descent is free.
        let frame = sim.frames + 1_000;
        sim.pacer
            .on_present_called(frame, start.call_ns - 100 * US, start.call_ns + 20 * US);
        let reading = sim
            .pacer
            .on_reading(frame, Some(start.target_ns + 2 * t))
            .expect("a reading");
        assert_eq!((reading.late, reading.floor), (2, 2));
        assert!(!sim.pacer.reserve().descent_held(), "m may descend");
    }

    /// What a reading hands out of the pacer it found
    /// ([`PaceReading::context`]).
    #[cfg(feature = "metrics")]
    mod context {
        use super::*;

        /// The `context` of `sim`'s newest reading.
        fn newest(sim: &Sim) -> ReadingContext {
            sim.readings.last().expect("a reading").context
        }

        /// A light window at 165 Hz on the GPU-end plan, its frames all
        /// read.
        fn settled() -> Sim {
            let mut sim = Sim::gpu_end(DELL, 1, 850 * US as i64, 600 * US, 300 * US);
            sim.run(300);
            sim.deliver(sim.now + 100 * MS);
            sim
        }

        /// A frame after a rest is read as planned after idle, the frames
        /// before and after it are not; on the GPU-end plan it is led for
        /// it, on the call-lead plan as any frame is.
        #[test]
        fn a_frame_after_a_rest_is_read_as_after_idle() {
            let check = |name: &str, mut sim: Sim, lead| {
                let from = sim.readings.len();
                sim.run(6);
                sim.deliver(sim.now + 100 * MS);
                let read: Vec<(bool, LeadCause)> = sim.readings[from..]
                    .iter()
                    .map(|reading| (reading.context.after_idle, reading.context.lead))
                    .collect();
                let mut expected = vec![(false, LeadCause::Warm); 6];
                expected[0] = (true, lead);
                assert_eq!(read, expected, "{name}");
            };
            check("GPU end", settled(), LeadCause::AfterIdle);
            let mut call = dell(600 * US);
            call.run(300);
            call.deliver(call.now + 100 * MS);
            check("call", call, LeadCause::Warm);
        }

        /// The lowest floor is the one the reading found, not the one it
        /// leaves: the reading that lowers it from 2 to 1 says 2, the next
        /// says 1. None before the startup probes end.
        #[test]
        fn a_reading_says_the_lowest_floor_it_found() {
            let mut sim = a_recheck_due(true);
            assert_eq!(sim.readings[0].context.lowest, None, "at startup");
            assert_eq!(newest(&sim).lowest, Some(2));
            sim.stop = Some(|pacer| pacer.base == Some(1));
            sim.run(100);
            assert!(sim.stopped, "lowered");
            assert_eq!(newest(&sim).lowest, Some(2), "the one that lowers it");
            sim.stop = None;
            sim.stopped = false;
            let next = sim.readings.len();
            assert!(sim.run_until(10, |sim| sim.readings.len() > next));
            assert_eq!(sim.readings[next].context.lowest, Some(1), "the next");
        }

        /// A frame called for one of the pacer's measurements, or with its
        /// GPU asleep, says so, after idle or not.
        #[test]
        fn a_reading_says_what_its_lead_was_planned_for() {
            let mut sim = with_a_check();
            let (id, start) = call_the_check(&mut sim);
            let check = sim
                .pacer
                .on_reading(id, Some(start.target_ns + DELL.period_ns));
            assert_eq!(check.expect("a reading").context.lead, LeadCause::Check);

            let mut sim = a_recheck_due(false);
            // The next frame's reading: each frame has one, in order, but
            // the first few, read before the grid had an anchor.
            let first = (sim.frames - sim.unjudged) as usize;
            sim.run(8);
            sim.deliver(sim.now + 100 * MS);
            let leads: Vec<LeadCause> = sim.readings[first..]
                .iter()
                .map(|reading| reading.context.lead)
                .collect();
            let mut expected = vec![LeadCause::Warm; 8];
            expected[..3].fill(LeadCause::Recheck);
            assert_eq!(leads, expected);

            // Frame 303 in a stream, 304 after a rest.
            const fn unwarmed(id: u64) -> bool {
                id == 303 || id == 304
            }
            let mut sim = settled();
            sim.unwarmed_of = Some(unwarmed);
            sim.armed = true;
            sim.late_start = MS;
            assert_eq!(sim.frames, 300);
            let mut read = Vec::new();
            for frames in [4, 1] {
                sim.run(frames);
                sim.deliver(sim.now + 100 * MS);
                let context = newest(&sim);
                read.push((context.after_idle, context.lead));
            }
            assert_eq!(
                read,
                [(false, LeadCause::Unwarmed), (true, LeadCause::Unwarmed)]
            );
        }

        /// A lowest the ladder set is rechecked until two rechecks read the
        /// path unchanged: the readings find each state in turn.
        #[test]
        fn a_reading_says_where_the_recheck_stood() {
            let mut sim = dell(600 * US);
            sim.run(200);
            sim.deadline += DELL.period_ns;
            assert!(sim.run_until(20_000, |sim| sim.pacer.recheck == Some(Recheck::Done)));
            assert_eq!(
                newest(&sim).recheck,
                Some(RecheckState::Running { last: true }),
                "the reading that ends them"
            );
            sim.run(1);
            let mut states: Vec<Option<RecheckState>> = sim
                .readings
                .iter()
                .map(|reading| reading.context.recheck)
                .collect();
            states.dedup();
            assert_eq!(
                states,
                [
                    None,
                    Some(RecheckState::Armed { last: false }),
                    Some(RecheckState::Running { last: false }),
                    Some(RecheckState::Armed { last: true }),
                    Some(RecheckState::Running { last: true }),
                    Some(RecheckState::Done),
                ]
            );
        }

        /// From a lowering to its end, the readings find the lowest before
        /// it and where that one's recheck stood. A real one, its path back
        /// a refresh shallower after the recheck was done, until enough
        /// steady readings confirm it; a false one, until a reading brings
        /// the lowest back.
        #[test]
        fn a_reading_says_what_a_lowering_would_give_back() {
            type Found = (
                Option<i64>,
                Option<RecheckState>,
                Option<(i64, Option<RecheckState>)>,
            );
            fn found(sim: &Sim, from: usize) -> Vec<Found> {
                let mut found: Vec<Found> = sim.readings[from..]
                    .iter()
                    .map(|reading| reading.context)
                    .map(|context| (context.lowest, context.recheck, context.unconfirmed))
                    .collect();
                found.dedup();
                found
            }
            let armed = Some(RecheckState::Armed { last: false });
            let done = Some(RecheckState::Done);

            let mut sim = a_rechecked_lowest();
            sim.deadline -= DELL.period_ns;
            sim.run(200);
            let from = sim.readings.len();
            sim.after_idle(1_000 * MS);
            sim.run(40);
            assert_eq!(
                found(&sim, from),
                [
                    (Some(2), done, None),
                    (Some(1), armed, Some((2, done))),
                    (Some(1), armed, None),
                ],
                "confirmed"
            );

            let mut sim = a_false_lowest();
            let from = sim.readings.len();
            sim.after_idle(600 * MS);
            sim.run(40);
            assert_eq!(
                found(&sim, from),
                [
                    (Some(1), None, Some((2, None))),
                    (Some(2), Some(RecheckState::Armed { last: true }), None),
                ],
                "brought back"
            );
        }

        /// A frame in flight as the window leaves its path is read against
        /// no lowest floor: the one standing is the new path's. The path
        /// back, its own frames are read against its own again.
        #[test]
        fn a_frame_of_a_path_since_left_finds_no_lowest() {
            let full_screen = PacePath {
                full_screen: true,
                ..PacePath::WINDOWED
            };
            let mut sim = a_rechecked_lowest();
            for path in [full_screen, PacePath::WINDOWED] {
                sim.run(1);
                sim.pacer.set_path(path);
                let (_, id, glass) = sim.queue.pop_front().expect("a frame in flight");
                // As if a lowering on the path come to had not settled yet.
                let lowered = sim.pacer.lowered_from.replace((3, None, 0));
                let left = sim.pacer.on_reading(id, glass).expect("a reading");
                sim.pacer.lowered_from = lowered;
                assert_eq!(
                    left.context,
                    ReadingContext {
                        after_idle: left.context.after_idle,
                        lead: left.context.lead,
                        ..ReadingContext::default()
                    }
                );
                sim.deliver(sim.now + 100 * MS);
            }
            assert_eq!(sim.pacer.base, Some(2), "the path's own again");
            sim.run(2);
            sim.deliver(sim.now + 100 * MS);
            let back = newest(&sim);
            assert_eq!(
                (back.lowest, back.recheck),
                (Some(2), Some(RecheckState::Done))
            );
        }
    }
}
