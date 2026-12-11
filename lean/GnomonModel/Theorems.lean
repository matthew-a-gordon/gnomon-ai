/-
The theorems about the merge model, stated from ADR-0007's wording and
reviewed before any proof (ADR-0031). A change to a statement, as against a
proof, is called out in the pull request body (CODING_STANDARDS.md).

"Versions" are read point-wise: two histories give the same Versions when
every As-of read, at every known-at (after `k` transactions) and every
valid-at day, gives the same values.
-/
import GnomonModel.NeverExisted

namespace Gnomon

/-- T1. ADR-0007: "An Episode Retraction is not ranked: from its Recorded
time on, the merge counts none of the retracted Episode's Contributions and
none of its bound statements ... The Versions then come out as an Erasure of
the Episode would leave them, at every later write too."

Transaction `r` retracts Episode `e`. Every read after it, under any other
Erasures, equals the read with `e` erased as well. Erasure deletes `e`'s rows
and merges again from what remains; another Episode's End of validity keeps
the end it was stored with. -/
theorem retract_episode_reads_as_erasure
    (c : Case) (r e : Nat) (hr : c.sequence[r]? = some (.retractEpisode e))
    (er : Erased) (k : Nat) (hk : r < k) (node : Nat) (d : Day) :
    readAt c (stored c) er k node d = readAt c (stored c) (er.eraseEpisode e) k node d := by
  obtain ⟨r', hr', hmem⟩ := stored_retracts c hr
  have hret : (stored c).retractedBy e k = true := by
    simp only [Stored.retractedBy, List.any_eq_true]
    exact ⟨(e, r'), hmem, by simp; omega⟩
  have hcand : ∀ p, candidates c (stored c) er k node p d =
      candidates c (stored c) (er.eraseEpisode e) k node p d := by
    intro p
    apply List.filter_congr
    intro x _
    by_cases hx : x.episode = e
    · simp [counts, hx, hret]
    · simp [counts, Erased.episodeGone, Erased.eraseEpisode, hx]
  simp only [readAt, valueAt, winner, hcand]
  rfl

/-- T2. ADR-0007: "With ranked merge on, Authority ranks statements as it
ranks values. A Correction, End of validity or Retraction from a
lower-Authority Episode loses to the values a higher-Authority Episode
supplied where their Valid times overlap."

Transaction `t` is an End of validity of `node` citing Episode `lo`. `h` is a
Contribution of a higher-Authority Episode to the same Node and property that
covers day `d` and is in effect in the read, a value or a null: Authority
ranks statements as it ranks values. The read may be any later one, under any
Erasures, and `h` itself may lose to something else. Then the winner at `d` is never
one of the End of validity's nulls, which are the only Contributions recorded
at `t`. -/
theorem lower_authority_end_of_validity_never_ends_higher_value
    (c : Case) (hranked : c.ranked = true)
    (t node lo : Nat) (at_ : Day) (ht : c.sequence[t]? = some (.endValidity node lo at_))
    (er : Erased) (k : Nat) (p : Property) (d : Day)
    (h : Contribution) (hmem : h ∈ (stored c).contributions)
    (hnode : h.node = node) (hprop : h.property = p) (hcov : h.valid.covers d)
    (hcount : counts c (stored c) er k h)
    (hauth : (c.ep lo).authority < (c.ep h.episode).authority) :
    ∀ w, winner c (stored c) er k node p d = some w → w.tx ≠ t := by
  intro w hw htx
  obtain ⟨_, hmax⟩ := maxByKey_spec hw
  have hwmem := (maxByKey_spec hw).1
  rw [mem_candidates] at hwmem
  obtain ⟨hwe, _, _⟩ := stored_endValidity c ht w hwmem.1 htx
  have hh : h ∈ candidates c (stored c) er k node p d :=
    mem_candidates.2 ⟨hmem, hnode, hprop, hcov, hcount⟩
  have := hmax h hh
  simp [key, keyLt, hranked, hwe, hauth] at this

/-- T3. ADR-0007: the losing statement "stays held, like any losing
Contribution, and takes effect if the higher-Authority Episode is erased."

`n` is a null the End of validity at `t` stored, in effect at `d`. If every
Contribution in effect that outranks it is of Episode `hi`, then once `hi` is
erased the property has no value at `d`. -/
theorem held_end_of_validity_takes_effect_after_erasure
    (c : Case) (t node lo hi : Nat) (at_ : Day)
    (ht : c.sequence[t]? = some (.endValidity node lo at_)) (hlo : lo ≠ hi)
    (er : Erased) (k : Nat) (p : Property) (d : Day)
    (n : Contribution) (hn : n ∈ (stored c).contributions) (hntx : n.tx = t)
    (hnp : n.property = p) (hnnode : n.node = node) (hncov : n.valid.covers d)
    (hncount : counts c (stored c) er k n)
    (honly : ∀ x ∈ candidates c (stored c) er k node p d,
      keyLt (key c n) (key c x) = true → x.episode = hi) :
    valueAt c (stored c) (er.eraseEpisode hi) k node p d = none := by
  obtain ⟨hne, _, _⟩ := stored_endValidity c ht n hn hntx
  -- `n` is still in effect once `hi` is erased.
  have hn' : n ∈ candidates c (stored c) (er.eraseEpisode hi) k node p d := by
    refine mem_candidates.2 ⟨hn, hnnode, hnp, hncov, ?_⟩
    simp only [counts, Erased.episodeGone, Erased.eraseEpisode, List.contains_cons] at hncount ⊢
    simp [hne, hlo] at hncount ⊢
    exact hncount
  unfold valueAt winner
  match hw : maxByKey c (candidates c (stored c) (er.eraseEpisode hi) k node p d) with
  | none => simp
  | some w =>
    obtain ⟨hwmem, hmax⟩ := maxByKey_spec hw
    rw [mem_candidates] at hwmem
    obtain ⟨hwst, hwnode, hwp, hwcov, hwcount⟩ := hwmem
    -- `w` is not of `hi`, and was in effect before `hi` was erased.
    have hwhi : w.episode ≠ hi := by
      intro h
      simp [counts, Erased.episodeGone, Erased.eraseEpisode, h] at hwcount
    have hwold : w ∈ candidates c (stored c) er k node p d := by
      refine mem_candidates.2 ⟨hwst, hwnode, hwp, hwcov, ?_⟩
      simp only [counts, Erased.episodeGone, Erased.eraseEpisode, List.contains_cons] at hwcount ⊢
      simp [hwhi] at hwcount ⊢
      exact hwcount
    -- Neither outranks the other, so they are the same Contribution's key,
    -- and `w` was recorded at the End of validity.
    have h1 : keyLt (key c n) (key c w) = false := by
      cases hk : keyLt (key c n) (key c w)
      · rfl
      · exact absurd (honly w hwold hk) hwhi
    have heq := keyLt_eq_of_not (hmax n hn') h1
    have hwtx : w.tx = t := by
      simp only [key, Prod.mk.injEq] at heq
      omega
    obtain ⟨_, hwv, _⟩ := stored_endValidity c ht w hwst hwtx
    simp [hwv]

/-- T4. Erasing two Episodes in either order gives the same Versions. -/
theorem erasures_commute
    (c : Case) (er : Erased) (a b k node : Nat) (d : Day) :
    readAt c (stored c) ((er.eraseEpisode a).eraseEpisode b) k node d =
      readAt c (stored c) ((er.eraseEpisode b).eraseEpisode a) k node d := by
  have hcand : ∀ p, candidates c (stored c) ((er.eraseEpisode a).eraseEpisode b) k node p d =
      candidates c (stored c) ((er.eraseEpisode b).eraseEpisode a) k node p d := by
    intro p
    apply List.filter_congr
    intro x _
    simp only [counts, Erased.episodeGone, Erased.eraseEpisode, List.contains_cons]
    cases x.episode == a <;> cases x.episode == b <;> simp
  simp only [readAt, valueAt, winner, hcand]
  rfl

/-! ## T1b: when Episode Retraction reads as if the Episode never existed

T1 reads Erasure as the SQL does it (0005_erasure.sql): delete the Episode's
rows and merge again, keeping another Episode's End of validity with the end
it was stored with. ADR-0007's Erasure wording ("deletes the erased Episode's
Contributions ... then recomputes") agrees. The 0005 header used to say "the
history as if the Episode had never existed", which is a different reading:
replay the sequence without the Episode. It now says what the SQL does and
cites T1b (#342). The two differ when another Episode ended a Version that
the erased Episode helped make. Under that reading T1 is false, as the case
below shows. -/

/-- T1b. T1 under the other reading of Erasure: from its Recorded
time on, Retract Episode gives the Versions the sequence would give if the
Episode never existed, provided that before the Retraction no other Episode
ended a Version of a Node the Episode contributed to.

Two more hypotheses keep the sequences comparable. `r` is the first Retract
Episode of `e`. No batch after `r` cites `e`: the Store refuses such a batch
whole (ADR-0028), which would drop the other writes in it, while without `e`
they are accepted. -/
theorem retract_episode_reads_as_never_existed
    (c : Case) (r e : Nat) (hr : c.sequence[r]? = some (.retractEpisode e))
    (hfirst : ∀ i < r, c.sequence[i]? ≠ some (.retractEpisode e))
    (hlater : ∀ t ws, r < t → c.sequence[t]? = some (.writes ws) → ∀ w ∈ ws, w.episode ≠ e)
    (hends : ∀ t n e' d, c.sequence[t]? = some (.endValidity n e' d) → t < r → e' ≠ e →
      ∀ x ∈ (stored c).contributions, x.node = n → x.episode ≠ e)
    (er : Erased) (k : Nat) (hk : r < k) (node : Nat) (d : Day) :
    readAt c (stored c) er k node d =
      readAt (c.withoutEpisode e) (stored (c.withoutEpisode e)) er k node d := by
  have hW := (without_invariant c r e hr hfirst hlater hends c.sequence.length).1
  have hlen : (c.withoutEpisode e).sequence.length = c.sequence.length := by
    simp [Case.withoutEpisode]
  rw [prefixState_length, ← hlen, prefixState_length] at hW
  obtain ⟨r', hr', hmem⟩ := stored_retracts c hr
  have hret : (stored c).retractedBy e k = true := by
    simp only [Stored.retractedBy, List.any_eq_true]
    exact ⟨(e, r'), hmem, by simp; omega⟩
  have hcand : ∀ p, candidates (c.withoutEpisode e) (stored (c.withoutEpisode e)) er k node p d =
      candidates c (stored c) er k node p d := by
    intro p
    rw [candidates_without hW]
    apply filter_ne_of_all
    intro x hx hxe
    rw [mem_candidates] at hx
    simp [counts, hxe, hret] at hx
  simp only [readAt, valueAt, winner, hcand, maxByKey_without]
  rfl

/-- Episode 0 states "a" on days [1, 10) and Episode 1 states "a" on
[10, 20), so one Version holds "a" on [1, 20). Episode 2 ends it at day 5,
which stores nulls on [5, 20). Then Episode 0 is retracted. -/
def t1Counterexample : Case where
  ranked := false
  episodes := [⟨0, 1, 0⟩, ⟨0, 1, 0⟩, ⟨0, 1, 0⟩]
  nodeScopes := [0]
  edges := []
  sequence := [
    .writes [{ node := 0, episode := 0, valid := ⟨some 1, some 10⟩, values := [(.name, some "a")] }],
    .writes [{ node := 0, episode := 1, valid := ⟨some 10, some 20⟩, values := [(.name, some "a")] }],
    .endValidity 0 2 5,
    .retractEpisode 0]

/-- After the Retraction, day 12 reads as it does after an Erasure of
Episode 0 (no name). As if Episode 0 never existed, the End of validity is
refused, because no Version holds across day 5, and day 12 reads "a". So T1
is false under that reading. -/
example :
    readAt t1Counterexample (stored t1Counterexample) {} 4 0 12 = [] ∧
    readAt t1Counterexample (stored t1Counterexample) (({} : Erased).eraseEpisode 0) 4 0 12 = [] ∧
    (elaborate (t1Counterexample.withoutEpisode 0)).1 = [true, true, false, true] ∧
    readAt (t1Counterexample.withoutEpisode 0) (stored (t1Counterexample.withoutEpisode 0))
      {} 4 0 12 = [(.name, "a")] := by
  decide

end Gnomon
