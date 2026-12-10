/-
PROTOTYPE. Lemmas the theorems of Theorems.lean are proved from.
-/
import GnomonModel.Model

namespace Gnomon

/-! ## The merge order -/

theorem keyLt_irrefl (a : Int × Int × Nat × Nat) : keyLt a a = false := by
  obtain ⟨a1, a2, a3, a4⟩ := a
  simp [keyLt]

theorem keyLt_false_trans {a b c : Int × Int × Nat × Nat}
    (hab : keyLt a b = false) (hbc : keyLt b c = false) : keyLt a c = false := by
  obtain ⟨a1, a2, a3, a4⟩ := a
  obtain ⟨b1, b2, b3, b4⟩ := b
  obtain ⟨c1, c2, c3, c4⟩ := c
  simp [keyLt] at *
  omega

theorem keyLt_asymm {a b : Int × Int × Nat × Nat} (h : keyLt a b = true) : keyLt b a = false := by
  obtain ⟨a1, a2, a3, a4⟩ := a
  obtain ⟨b1, b2, b3, b4⟩ := b
  simp [keyLt] at *
  omega

theorem keyLt_eq_of_not {a b : Int × Int × Nat × Nat}
    (hab : keyLt a b = false) (hba : keyLt b a = false) : a = b := by
  obtain ⟨a1, a2, a3, a4⟩ := a
  obtain ⟨b1, b2, b3, b4⟩ := b
  simp [keyLt] at *
  refine ⟨?_, ?_, ?_, ?_⟩ <;> omega

theorem maxByKey_none {c : Case} {l : List Contribution} (h : maxByKey c l = none) : l = [] := by
  cases l with
  | nil => rfl
  | cons x xs =>
    simp only [maxByKey] at h
    split at h <;> (try split at h) <;> simp at h

/-- The winner is one of the candidates, and no candidate outranks it. -/
theorem maxByKey_spec {c : Case} : ∀ {l : List Contribution} {w : Contribution},
    maxByKey c l = some w → w ∈ l ∧ ∀ y ∈ l, keyLt (key c w) (key c y) = false
  | [], w, h => by simp [maxByKey] at h
  | x :: xs, w, h => by
    simp only [maxByKey] at h
    split at h
    · rename_i hn
      have := maxByKey_none hn
      subst this
      simp at h
      subst h
      simp [keyLt_irrefl]
    · rename_i y hy
      obtain ⟨hymem, hymax⟩ := maxByKey_spec hy
      split at h
      · rename_i hlt
        simp at h
        subst h
        refine ⟨List.mem_cons_of_mem _ hymem, ?_⟩
        intro z hz
        cases hz with
        | head => exact keyLt_asymm hlt
        | tail _ hz => exact hymax z hz
      · rename_i hlt
        simp at h
        subst h
        refine ⟨List.mem_cons_self .., ?_⟩
        intro z hz
        cases hz with
        | head => exact keyLt_irrefl _
        | tail _ hz => exact keyLt_false_trans (by simpa using hlt) (hymax z hz)

theorem mem_candidates {c : Case} {s : Stored} {er : Erased} {k node : Nat} {p : Property}
    {d : Day} {x : Contribution} :
    x ∈ candidates c s er k node p d ↔
      x ∈ s.contributions ∧ x.node = node ∧ x.property = p ∧ x.valid.covers d = true ∧
        counts c s er k x = true := by
  simp [candidates, and_assoc]

/-! ## What elaboration stores -/

theorem step_retractions_mono (c : Case) (s : Stored) (t : Nat) (tx : Tx) :
    ∀ y ∈ s.retractions, y ∈ (step c s t tx).2.retractions := by
  intro y hy
  cases tx with
  | writes ws => simp only [step]; split <;> simpa
  | endValidity n e d => simp only [step]; split <;> simpa
  | retractEpisode e => simp only [step]; split <;> simp [hy]

theorem elaborateFrom_retractions_mono (c : Case) :
    ∀ (txs : List Tx) (t : Nat) (s : Stored),
      ∀ y ∈ s.retractions, y ∈ (elaborateFrom c t s txs).2.retractions
  | [], _, _, y, hy => by simpa [elaborateFrom]
  | tx :: rest, t, s, y, hy => by
    simp only [elaborateFrom]
    exact elaborateFrom_retractions_mono c rest (t + 1) _ y (step_retractions_mono c s t tx y hy)

/-- A Retract Episode at transaction `t + i` leaves the Episode retracted at
some Recorded time no later. -/
theorem elaborateFrom_retracts (c : Case) :
    ∀ (txs : List Tx) (t : Nat) (s : Stored) (i e : Nat),
      txs[i]? = some (.retractEpisode e) →
      ∃ r, r ≤ t + i ∧ (e, r) ∈ (elaborateFrom c t s txs).2.retractions
  | [], _, _, _, _, h => by simp at h
  | tx :: rest, t, s, 0, e, h => by
    simp at h
    subst h
    simp only [elaborateFrom, step]
    split
    · rename_i hr
      simp only [Stored.retractedBy, List.any_eq_true, Bool.and_eq_true, beq_iff_eq,
        decide_eq_true_eq] at hr
      obtain ⟨⟨e', r⟩, hmem, he, hlt⟩ := hr
      subst he
      exact ⟨r, by omega, elaborateFrom_retractions_mono c rest _ _ _ hmem⟩
    · exact ⟨t, by omega, elaborateFrom_retractions_mono c rest _ _ _ (by simp)⟩
  | tx :: rest, t, s, i + 1, e, h => by
    simp at h
    simp only [elaborateFrom]
    obtain ⟨r, hr, hmem⟩ := elaborateFrom_retracts c rest (t + 1) _ i e h
    exact ⟨r, by omega, hmem⟩

theorem stored_retracts (c : Case) {r e : Nat} (h : c.sequence[r]? = some (.retractEpisode e)) :
    ∃ r', r' ≤ r ∧ (e, r') ∈ (stored c).retractions := by
  have := elaborateFrom_retracts c c.sequence 0 {} r e h
  simpa [stored, elaborate] using this

/-- Each transaction stores only Contributions recorded at it. -/
theorem step_contributions (c : Case) (s : Stored) (t : Nat) (tx : Tx) :
    ∀ x ∈ (step c s t tx).2.contributions, x ∈ s.contributions ∨ x.tx = t := by
  intro x hx
  cases tx with
  | writes ws =>
    simp only [step] at hx
    split at hx
    · exact .inl hx
    · simp only [List.mem_append] at hx
      rcases hx with hx | hx
      · exact .inl hx
      · right
        simp only [writeContributions, List.mem_flatMap, List.mem_map] at hx
        obtain ⟨_, _, _, _, rfl⟩ := hx
        rfl
  | endValidity n e d =>
    simp only [step] at hx
    split at hx
    · exact .inl hx
    · simp only [List.mem_append, List.mem_filterMap] at hx
      rcases hx with hx | hx
      · exact .inl hx
      · right
        obtain ⟨⟨p, v⟩, _, hv⟩ := hx
        cases v <;> simp at hv
        subst hv
        rfl
  | retractEpisode e =>
    simp only [step] at hx
    split at hx <;> exact .inl hx

/-- An End of validity stores nulls of its own Episode for its own Node. -/
theorem step_endValidity (c : Case) (s : Stored) (t n e : Nat) (d : Day) :
    ∀ x ∈ (step c s t (.endValidity n e d)).2.contributions,
      x ∈ s.contributions ∨ (x.episode = e ∧ x.value = none ∧ x.node = n) := by
  intro x hx
  simp only [step] at hx
  split at hx
  · exact .inl hx
  · simp only [List.mem_append, List.mem_filterMap] at hx
    rcases hx with hx | hx
    · exact .inl hx
    · right
      obtain ⟨⟨p, v⟩, _, hv⟩ := hx
      cases v <;> simp at hv
      subst hv
      exact ⟨rfl, rfl, rfl⟩

theorem elaborateFrom_contributions (c : Case) :
    ∀ (txs : List Tx) (t : Nat) (s : Stored),
      ∀ x ∈ (elaborateFrom c t s txs).2.contributions, x ∈ s.contributions ∨ t ≤ x.tx
  | [], _, _, x, hx => by simp [elaborateFrom] at hx; exact .inl hx
  | tx :: rest, t, s, x, hx => by
    simp only [elaborateFrom] at hx
    rcases elaborateFrom_contributions c rest (t + 1) _ x hx with hx | hx
    · rcases step_contributions c s t tx x hx with hx | hx
      · exact .inl hx
      · exact .inr (by omega)
    · exact .inr (by omega)

/-- What is recorded at an End of validity: nulls of its Episode for its Node. -/
theorem elaborateFrom_endValidity (c : Case) :
    ∀ (txs : List Tx) (t : Nat) (s : Stored) (i n e : Nat) (d : Day),
      (∀ y ∈ s.contributions, y.tx < t) →
      txs[i]? = some (.endValidity n e d) →
      ∀ x ∈ (elaborateFrom c t s txs).2.contributions, x.tx = t + i →
        x.episode = e ∧ x.value = none ∧ x.node = n
  | [], _, _, _, _, _, _, _, h, _, _, _ => by simp at h
  | tx :: rest, t, s, 0, n, e, d, hs, h, x, hx, htx => by
    simp at h
    subst h
    simp only [elaborateFrom] at hx
    rcases elaborateFrom_contributions c rest (t + 1) _ x hx with hx | hx
    · rcases step_endValidity c s t n e d x hx with hx | hx
      · have := hs x hx; omega
      · exact hx
    · omega
  | tx :: rest, t, s, i + 1, n, e, d, hs, h, x, hx, htx => by
    simp at h
    simp only [elaborateFrom] at hx
    refine elaborateFrom_endValidity c rest (t + 1) _ i n e d ?_ h x hx (by omega)
    intro y hy
    rcases step_contributions c s t tx y hy with hy | hy
    · have := hs y hy; omega
    · omega

theorem stored_endValidity (c : Case) {t n e : Nat} {d : Day}
    (h : c.sequence[t]? = some (.endValidity n e d)) :
    ∀ x ∈ (stored c).contributions, x.tx = t → x.episode = e ∧ x.value = none ∧ x.node = n := by
  intro x hx htx
  exact elaborateFrom_endValidity c c.sequence 0 {} t n e d (by simp) h x hx (by simpa using htx)

end Gnomon
