/-
  The Space-key controller of blurt, modelled one-to-one on `src/keyctl.rs`,
  with machine-checked proofs of the properties the user relies on:

  * a disconnect always releases Space;
  * after the thumb lifts, Space is released no later than CAP + TAIL;
  * Space is not released before the last spoken frame has been played
    (unless the recorder went away or the wait timed out);
  * once that frame has been played, Space stays down for the TAIL too;
  * if the phone stops sending audio while Space is held, Space is released;
  * from every state where Space is held, a release is reachable:
    Space can never get stuck.

  Times are nanoseconds, positions are audio frames; both are naturals.
-/
namespace Blurt

structure Config where
  cap : Nat
  tail : Nat
  deadman : Nat

structure Pending where
  target : Nat
  deadline : Nat
  tailUntil : Option Nat
deriving DecidableEq, Repr

structure Ctl where
  held : Bool
  pending : Option Pending
deriving DecidableEq, Repr

inductive Ev where
  | down
  | up (target now : Nat)
  | tick (now played : Nat) (recorderAlive : Bool) (audioAge : Nat)
  | disconnect

inductive Act where
  | press | release | nothing
deriving DecidableEq, Repr

def released : Ctl := ⟨false, none⟩

/-- When the tail starts: already started, or now if the target frame was played
    or the deadline passed. -/
def tailStart (p : Pending) (now played tail : Nat) : Option Nat :=
  match p.tailUntil with
  | some t => some t
  | none => if p.target ≤ played ∨ p.deadline ≤ now then some (now + tail) else none

def step (c : Config) (s : Ctl) : Ev → Ctl × Act
  | .down => if s.held then (⟨true, none⟩, .nothing) else (⟨true, none⟩, .press)
  | .up target now =>
      if s.held ∧ s.pending = none then (⟨true, some ⟨target, now + c.cap, none⟩⟩, .nothing)
      else (s, .nothing)
  | .disconnect => if s.held then (released, .release) else (released, .nothing)
  | .tick now played alive age =>
      if s.held = false then (s, .nothing) else
      match s.pending with
      | none => if c.deadman < age then (released, .release) else (s, .nothing)
      | some p =>
        if p.deadline + c.tail ≤ now ∨ alive = false then (released, .release) else
        match tailStart p now played c.tail with
        | some t =>
            if t ≤ now then (released, .release)
            else (⟨true, some { p with tailUntil := some t }⟩, .nothing)
        | none => (⟨true, some { p with tailUntil := none }⟩, .nothing)

/-! ### Disconnect -/

theorem disconnect_releases (c : Config) (s : Ctl) :
    (step c s .disconnect).1.held = false := by
  cases h : s.held <;> simp [step, h, released]

theorem disconnect_sends_release (c : Config) (s : Ctl) (h : s.held = true) :
    (step c s .disconnect).2 = .release := by
  simp [step, h]

/-! ### Bounded wait after the thumb lifts -/

/-- Any tick at or after deadline + tail releases a pending key. -/
theorem release_by_deadline (c : Config) (s : Ctl) (p : Pending)
    (hh : s.held = true) (hp : s.pending = some p)
    (now played age : Nat) (alive : Bool) (hn : p.deadline + c.tail ≤ now) :
    (step c s (.tick now played alive age)).1.held = false := by
  simp [step, hh, hp, hn, released]

/-- Lifting the thumb at time t0 means Space is up by t0 + CAP + TAIL,
    whatever the audio, the recorder or the network do meanwhile. -/
theorem bounded_wait (c : Config) (s : Ctl) (target t0 : Nat)
    (hh : s.held = true) (hp : s.pending = none)
    (now played age : Nat) (alive : Bool) (hn : t0 + c.cap + c.tail ≤ now) :
    (step c (step c s (.up target t0)).1 (.tick now played alive age)).1.held = false := by
  have hup : (step c s (.up target t0)).1 = ⟨true, some ⟨target, t0 + c.cap, none⟩⟩ := by
    simp [step, hh, hp]
  rw [hup]
  exact release_by_deadline c _ ⟨target, t0 + c.cap, none⟩ rfl rfl now played age alive hn

/-! ### Never early -/

/-- While the recorder is running, the wait hasn't timed out and the last spoken
    frame hasn't been played yet, Space stays down. -/
theorem no_early_release (c : Config) (s : Ctl) (p : Pending)
    (hh : s.held = true) (hp : s.pending = some p) (ht : p.tailUntil = none)
    (now played age : Nat)
    (hplay : played < p.target) (hdl : now < p.deadline) :
    (step c s (.tick now played true age)).1.held = true := by
  have h1 : ¬ (p.deadline + c.tail ≤ now) := by omega
  have h2 : tailStart p now played c.tail = none := by
    simp [tailStart, ht]; omega
  simp [step, hh, hp, h1, h2]

/-- The tick on which the last frame is first seen played does not release:
    the TAIL (time for the recorder to read it) is always granted. -/
theorem tail_granted (c : Config) (s : Ctl) (p : Pending)
    (hh : s.held = true) (hp : s.pending = some p) (ht : p.tailUntil = none)
    (htail : 0 < c.tail) (now played age : Nat) (hdl : now < p.deadline) :
    (step c s (.tick now played true age)).1.held = true := by
  have h1 : ¬ (p.deadline + c.tail ≤ now) := by omega
  by_cases hplay : p.target ≤ played
  · have h2 : tailStart p now played c.tail = some (now + c.tail) := by
      simp [tailStart, ht, hplay]
    have h3 : ¬ (now + c.tail ≤ now) := by omega
    simp [step, hh, hp, h1, h2, h3]
  · exact no_early_release c s p hh hp ht now played age (by omega) hdl

/-! ### Dead phone -/

/-- Holding with no audio from the phone for longer than DEADMAN releases. -/
theorem deadman_releases (c : Config) (s : Ctl) (hh : s.held = true) (hp : s.pending = none)
    (now played age : Nat) (alive : Bool) (ha : c.deadman < age) :
    (step c s (.tick now played alive age)).1.held = false := by
  simp [step, hh, hp, ha, released]

/-! ### Never stuck -/

/-- From any state with Space held there is a tick that releases it: either the
    audio stops (dead-man) or the release deadline passes. -/
theorem never_stuck (c : Config) (s : Ctl) (hh : s.held = true) :
    ∃ now age, (step c s (.tick now 0 true age)).1.held = false := by
  cases hp : s.pending with
  | none => exact ⟨0, c.deadman + 1, deadman_releases c s hh hp 0 0 (c.deadman + 1) true (by omega)⟩
  | some p =>
      exact ⟨p.deadline + c.tail, 0, release_by_deadline c s p hh hp _ 0 0 true (Nat.le_refl _)⟩

/-! ### No orphaned release timers -/

/-- A pending release only exists while Space is held. -/
def Inv (s : Ctl) : Prop := s.pending ≠ none → s.held = true

theorem inv_step (c : Config) (s : Ctl) (e : Ev) (h : Inv s) : Inv (step c s e).1 := by
  unfold Inv at *
  cases e with
  | down => cases hs : s.held <;> simp [step, hs]
  | up target now =>
      cases hs : s.held <;> by_cases hp : s.pending = none <;> simp_all [step]
  | disconnect => cases hs : s.held <;> simp [step, hs, released]
  | tick now played alive age =>
      cases hs : s.held
      · simp_all [step]
      · cases hp : s.pending with
        | none => by_cases ha : c.deadman < age <;> simp [step, hs, hp, ha, released]
        | some p =>
            by_cases h1 : p.deadline + c.tail ≤ now
            · simp [step, hs, hp, h1, released]
            · cases hal : alive
              · simp [step, hs, hp, h1, released]
              · cases ht : tailStart p now played c.tail with
                | none => simp [step, hs, hp, h1, ht]
                | some t => by_cases h2 : t ≤ now <;> simp [step, hs, hp, h1, ht, h2, released]

end Blurt
