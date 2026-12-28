/-
  The jitter buffer of blurt (`src/ring.rs`, `src/audio.rs`), modelled on its
  two counters: `w` frames written by the network side, `r` frames consumed by
  PipeWire. Proved here:

  * the fill level, which is the buffering delay, never exceeds the limit
    (250 ms in blurt), whatever the network does;
  * the consumer never reads past what was written, and `r` (frames played,
    used to time the release of Space) never goes backwards;
  * the shedding rule is optimal: cutting x frames keeps every cycle of the
    observed window at least SAFETY frames from running dry exactly when
    x ≤ (minimum slack − SAFETY). So blurt's cut is the largest safe one.
-/
namespace Blurt.Buffer

structure Ring where
  w : Nat
  r : Nat
deriving Repr

def fill (q : Ring) : Nat := q.w - q.r

/-- Producer: append `len` frames only if the fill stays within `limit`. -/
def push (limit len : Nat) (q : Ring) : Ring :=
  if q.w - q.r + len ≤ limit then { q with w := q.w + len } else q

/-- Consumer: consume up to `n` frames, never more than are available. -/
def advance (n : Nat) (q : Ring) : Ring :=
  { q with r := q.r + min n (q.w - q.r) }

def Inv (limit : Nat) (q : Ring) : Prop := q.r ≤ q.w ∧ fill q ≤ limit

theorem push_inv (limit len : Nat) (q : Ring) (h : Inv limit q) : Inv limit (push limit len q) := by
  unfold push Inv fill at *
  split <;> simp_all <;> omega

theorem advance_inv (limit n : Nat) (q : Ring) (h : Inv limit q) : Inv limit (advance n q) := by
  unfold advance Inv fill at *
  simp only
  omega

/-- Any interleaving of network pushes and PipeWire reads keeps the delay bounded. -/
inductive Op where
  | push (len : Nat)
  | advance (n : Nat)

def run (limit : Nat) : List Op → Ring → Ring
  | [], q => q
  | .push len :: ops, q => run limit ops (push limit len q)
  | .advance n :: ops, q => run limit ops (advance n q)

theorem delay_bounded (limit : Nat) (ops : List Op) :
    ∀ q, Inv limit q → fill (run limit ops q) ≤ limit ∧ (run limit ops q).r ≤ (run limit ops q).w := by
  induction ops with
  | nil => intro q h; exact ⟨h.2, h.1⟩
  | cons op ops ih =>
      intro q h
      cases op with
      | push len => exact ih _ (push_inv limit len q h)
      | advance n => exact ih _ (advance_inv limit n q h)

theorem played_monotone (n : Nat) (q : Ring) : q.r ≤ (advance n q).r := by
  simp [advance]

theorem push_keeps_played (limit len : Nat) (q : Ring) : (push limit len q).r = q.r := by
  unfold push; split <;> rfl

/-! ### Optimality of the cut -/

/-- Minimum of a list of slacks (frames left after each cycle of the window). -/
def minSlack : List Nat → Nat
  | [] => 0
  | [x] => x
  | x :: y :: rest => min x (minSlack (y :: rest))

/-- Cutting `x` frames shifts every slack down by `x`. Every cycle keeps at least
    `safety` spare frames exactly when `x + safety ≤ minSlack`. -/
theorem cut_safe_iff (safety x : Nat) :
    ∀ (l : List Nat), l ≠ [] → ((∀ s ∈ l, x + safety ≤ s) ↔ x + safety ≤ minSlack l) := by
  intro l
  induction l with
  | nil => intro h; exact absurd rfl h
  | cons a rest ih =>
      intro _
      cases rest with
      | nil => simp [minSlack]
      | cons b rest' =>
          have ih' := ih (by simp)
          simp only [minSlack] at *
          constructor
          · intro h
            have ha := h a (by simp)
            have hr : ∀ s ∈ b :: rest', x + safety ≤ s := fun s hs => h s (by simp [hs])
            have := ih'.mp hr
            omega
          · intro h s hs
            simp at hs
            rcases hs with rfl | hs
            · omega
            · exact ih'.mpr (by omega) s (by simpa using hs)

/-- blurt cuts `minSlack - safety`: safe, and one frame more would not be. -/
theorem blurt_cut_is_largest_safe (safety : Nat) (l : List Nat) (hl : l ≠ [])
    (hs : safety ≤ minSlack l) :
    (∀ s ∈ l, (minSlack l - safety) + safety ≤ s) ∧
    ¬ (∀ s ∈ l, (minSlack l - safety + 1) + safety ≤ s) := by
  constructor
  · exact (cut_safe_iff safety _ l hl).mpr (by omega)
  · intro h
    have := (cut_safe_iff safety _ l hl).mp h
    omega

end Blurt.Buffer
