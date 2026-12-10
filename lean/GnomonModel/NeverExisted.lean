/-
PROTOTYPE. Lemmas for T1b: when Retract Episode reads as if the Episode
never existed. The proof runs the sequence and the sequence without the
Episode side by side, and keeps one invariant: what the second stores is what
the first stores, less the Episode's rows.
-/
import GnomonModel.Lemmas

namespace Gnomon

/-! ## Running a sequence a transaction at a time -/

theorem elaborateFrom_append (c : Case) :
    ∀ (xs ys : List Tx) (t : Nat) (s : Stored),
      (elaborateFrom c t s (xs ++ ys)).2 =
        (elaborateFrom c (t + xs.length) (elaborateFrom c t s xs).2 ys).2
  | [], ys, t, s => by simp [elaborateFrom]
  | x :: xs, ys, t, s => by
    simp only [List.cons_append, elaborateFrom]
    rw [elaborateFrom_append c xs ys]
    have : t + 1 + xs.length = t + (xs.length + 1) := by omega
    simp [this]

/-- What the first `t` transactions store. -/
def prefixState (c : Case) (t : Nat) : Stored := (elaborateFrom c 0 {} (c.sequence.take t)).2

theorem prefixState_succ (c : Case) {t : Nat} {tx : Tx} (h : c.sequence[t]? = some tx) :
    prefixState c (t + 1) = (step c (prefixState c t) t tx).2 := by
  have hlt : t < c.sequence.length := by
    rcases Nat.lt_or_ge t c.sequence.length with h' | h'
    · exact h'
    · simp [List.getElem?_eq_none h'] at h
  unfold prefixState
  rw [List.take_add_one, h, Option.toList_some, elaborateFrom_append]
  simp [elaborateFrom, Nat.min_eq_left (Nat.le_of_lt hlt)]

theorem prefixState_none (c : Case) {t : Nat} (h : c.sequence[t]? = none) :
    prefixState c (t + 1) = prefixState c t := by
  unfold prefixState
  rw [List.take_add_one, h]
  simp

theorem prefixState_length (c : Case) : prefixState c c.sequence.length = stored c := by
  simp [prefixState, stored, elaborate]

theorem elaborateFrom_contributions_mono (c : Case) :
    ∀ (txs : List Tx) (t : Nat) (s : Stored),
      ∀ y ∈ s.contributions, y ∈ (elaborateFrom c t s txs).2.contributions
  | [], _, _, y, hy => by simpa [elaborateFrom]
  | tx :: rest, t, s, y, hy => by
    simp only [elaborateFrom]
    apply elaborateFrom_contributions_mono c rest (t + 1)
    cases tx with
    | writes ws => simp only [step]; split <;> simp [hy]
    | endValidity n e d => simp only [step]; split <;> simp [hy]
    | retractEpisode e => simp only [step]; split <;> simpa

/-- Whatever the first `t` transactions store, the whole sequence stores. -/
theorem prefixState_sub_stored (c : Case) (t : Nat) :
    ∀ y ∈ (prefixState c t).contributions, y ∈ (stored c).contributions := by
  intro y hy
  have happ := elaborateFrom_append c (c.sequence.take t) (c.sequence.drop t) 0 {}
  rw [List.take_append_drop] at happ
  have h := elaborateFrom_contributions_mono c (c.sequence.drop t)
    (0 + (c.sequence.take t).length) (prefixState c t) y hy
  simp only [stored, elaborate]
  rw [happ]
  exact h

/-- Every Episode Retraction was recorded by a Retract Episode at its
Recorded time. -/
theorem elaborateFrom_retractions_from (c : Case) :
    ∀ (txs : List Tx) (t : Nat) (s : Stored),
      ∀ y ∈ (elaborateFrom c t s txs).2.retractions,
        y ∈ s.retractions ∨ ∃ i, txs[i]? = some (.retractEpisode y.1) ∧ y.2 = t + i
  | [], _, _, y, hy => by simp [elaborateFrom] at hy; exact .inl hy
  | tx :: rest, t, s, y, hy => by
    simp only [elaborateFrom] at hy
    rcases elaborateFrom_retractions_from c rest (t + 1) _ y hy with hy | ⟨i, hi, hy2⟩
    · cases tx with
      | writes ws =>
        simp only [step] at hy; split at hy <;> exact .inl hy
      | endValidity n e d =>
        simp only [step] at hy; split at hy <;> exact .inl hy
      | retractEpisode e =>
        simp only [step] at hy
        split at hy
        · exact .inl hy
        · simp only [List.mem_append, List.mem_singleton] at hy
          rcases hy with hy | rfl
          · exact .inl hy
          · exact .inr ⟨0, by simp, by simp⟩
    · exact .inr ⟨i + 1, by simpa using hi, by omega⟩

theorem prefixState_retraction (c : Case) {t : Nat} {y : Nat × Nat}
    (hy : y ∈ (prefixState c t).retractions) :
    y.2 < t ∧ c.sequence[y.2]? = some (.retractEpisode y.1) := by
  rcases elaborateFrom_retractions_from c _ 0 {} y hy with hy | ⟨i, hi, hy2⟩
  · simp at hy
  · simp only [Nat.zero_add] at hy2
    subst hy2
    rw [List.getElem?_take] at hi
    split at hi
    · exact ⟨by assumption, hi⟩
    · simp at hi

/-! ## The invariant: the second stores the first's rows less the Episode's -/

/-- What `s'` stores is what `s` stores, less Episode `e`'s rows. -/
def Without (e : Nat) (s s' : Stored) : Prop :=
  s'.contributions = s.contributions.filter (fun x => x.episode != e) ∧
  s'.retractions = s.retractions.filter (fun y => y.1 != e)

theorem retractedBy_without {e : Nat} {s s' : Stored} (h : Without e s s') {e' k : Nat}
    (he : e' ≠ e) : s'.retractedBy e' k = s.retractedBy e' k := by
  rw [Stored.retractedBy, Stored.retractedBy, h.2]
  apply Bool.eq_iff_iff.mpr
  simp only [List.any_eq_true, List.mem_filter]
  constructor
  · rintro ⟨y, ⟨hy, _⟩, h2⟩
    exact ⟨y, hy, h2⟩
  · rintro ⟨y, hy, h2⟩
    have hy1 : y.1 = e' := by simp at h2; exact h2.1
    exact ⟨y, ⟨hy, by simp [hy1, he]⟩, h2⟩

theorem retractedBy_without_self {e : Nat} {s s' : Stored} (h : Without e s s') {k : Nat} :
    s'.retractedBy e k = false := by
  simp [Stored.retractedBy, h.2]
  intro a b _ h1 h2
  exact absurd h2 h1

theorem counts_without {c : Case} {e : Nat} {s s' : Stored} (h : Without e s s') {er : Erased}
    {k : Nat} {x : Contribution} (hx : x.episode ≠ e) :
    counts (c.withoutEpisode e) s' er k x = counts c s er k x := by
  simp only [counts, retractedBy_without h hx]
  rfl

/-- The candidates of the run without `e` are the first run's, less `e`'s. -/
theorem candidates_without {c : Case} {e : Nat} {s s' : Stored} (h : Without e s s')
    (er : Erased) (k node : Nat) (p : Property) (d : Day) :
    candidates (c.withoutEpisode e) s' er k node p d =
      (candidates c s er k node p d).filter (fun x => x.episode != e) := by
  unfold candidates
  rw [h.1, List.filter_filter, List.filter_filter]
  apply List.filter_congr
  intro x _
  by_cases hx : x.episode = e
  · simp [hx]
  · have hne : (x.episode != e) = true := by simpa using hx
    simp [hne, counts_without (c := c) h hx]

/-- The Contributions in effect for a Node, as `versionEnd` reads them. -/
theorem counted_without {c : Case} {e : Nat} {s s' : Stored} (h : Without e s s') (t node : Nat) :
    s'.contributions.filter (fun x => x.node == node && counts (c.withoutEpisode e) s' {} t x) =
      (s.contributions.filter (fun x => x.node == node && counts c s {} t x)).filter
        (fun x => x.episode != e) := by
  rw [h.1, List.filter_filter, List.filter_filter]
  apply List.filter_congr
  intro x _
  by_cases hx : x.episode = e
  · simp [hx]
  · have hne : (x.episode != e) = true := by simpa using hx
    simp [hne, counts_without (c := c) h hx]

theorem filter_ne_of_all {l : List Contribution} {e : Nat} (h : ∀ x ∈ l, x.episode ≠ e) :
    l.filter (fun x => x.episode != e) = l := by
  rw [List.filter_eq_self]
  intro x hx
  simp [h x hx]

theorem maxByKey_without (c : Case) (e : Nat) :
    ∀ l : List Contribution, maxByKey (c.withoutEpisode e) l = maxByKey c l
  | [] => rfl
  | x :: xs => by
    simp only [maxByKey, maxByKey_without c e xs]
    rfl

/-- Where no candidate in the first run is `e`'s, the reads of a Node agree,
and so does the end of each of its Versions. -/
theorem node_agrees {c : Case} {e : Nat} {s s' : Stored} (h : Without e s s') (t node : Nat)
    (hnone : ∀ x ∈ s.contributions, x.node = node → counts c s {} t x = true → x.episode ≠ e) :
    (∀ d, valuesAt (c.withoutEpisode e) s' t node d = valuesAt c s t node d) ∧
    (∀ d, versionEnd (c.withoutEpisode e) s' t node d = versionEnd c s t node d) := by
  have hcand : ∀ p d, candidates (c.withoutEpisode e) s' {} t node p d = candidates c s {} t node p d := by
    intro p d
    rw [candidates_without h]
    apply filter_ne_of_all
    intro x hx
    rw [mem_candidates] at hx
    exact hnone x hx.1 hx.2.1 hx.2.2.2.2
  have hvals : ∀ d, valuesAt (c.withoutEpisode e) s' t node d = valuesAt c s t node d := by
    intro d
    simp only [valuesAt, valueAt, winner, hcand, maxByKey_without]
  refine ⟨hvals, ?_⟩
  intro d
  have hb := counted_without (c := c) h t node
  rw [filter_ne_of_all] at hb
  · simp only [versionEnd, hb, hvals]
  · intro x hx
    simp only [List.mem_filter, Bool.and_eq_true, beq_iff_eq] at hx
    exact hnone x hx.1 hx.2.1 hx.2.2

theorem writeContributions_without (t e : Nat) (ws : List Write) :
    writeContributions t (ws.map fun w => if w.episode == e then { w with values := [] } else w) =
      (writeContributions t ws).filter (fun x => x.episode != e) := by
  unfold writeContributions
  rw [List.length_map, List.filter_flatMap]
  have : ∀ (l : List Write) (i : Nat),
      ((List.range' i l.length).zip
        (l.map fun w => if w.episode == e then { w with values := [] } else w)).flatMap
        (fun (iw : Nat × Write) => iw.2.values.map fun (p, v) =>
          ({ node := iw.2.node, episode := iw.2.episode, property := p, value := v,
             valid := iw.2.valid, tx := t, ord := iw.1 } : Contribution)) =
      ((List.range' i l.length).zip l).flatMap
        (fun (iw : Nat × Write) => (iw.2.values.map fun (p, v) =>
          ({ node := iw.2.node, episode := iw.2.episode, property := p, value := v,
             valid := iw.2.valid, tx := t, ord := iw.1 } : Contribution)).filter
            (fun x => x.episode != e)) := by
    intro l
    induction l with
    | nil => intro i; simp
    | cons w ws ih =>
      intro i
      simp only [List.length_cons, List.range'_succ, List.map_cons, List.zip_cons_cons,
        List.flatMap_cons, ih]
      congr 1
      by_cases hw : w.episode = e
      · simp [hw, List.filter_map, Function.comp_def]
      · simp [hw, List.filter_map, Function.comp_def]
        rw [List.filter_eq_self.2]
        intro _ _
        simpa using hw
  simpa [List.range_eq_range'] using this ws 0

/-! ## One transaction keeps the invariant -/

@[simp] theorem writeContributions_nil (t : Nat) : writeContributions t [] = [] := by
  simp [writeContributions]

theorem nulls_filter {node e' e : Nat} {d : Day} {stop : Option Day} {t : Nat} (l : List (Property × Value))
    (he : e' = e) :
    (l.filterMap fun (pv : Property × Value) => pv.2.map fun _ =>
      ({ node := node, episode := e', property := pv.1, value := none,
         valid := { start := some d, stop := stop }, tx := t, ord := 0 } : Contribution)).filter
        (fun x => x.episode != e) = [] := by
  rw [List.filter_eq_nil_iff]
  intro x hx
  simp only [List.mem_filterMap] at hx
  obtain ⟨⟨p, v⟩, _, hv⟩ := hx
  cases v <;> simp at hv
  subst hv
  simp [he]

theorem nulls_keep {node e' e : Nat} {d : Day} {stop : Option Day} {t : Nat} (l : List (Property × Value))
    (he : e' ≠ e) :
    (l.filterMap fun (pv : Property × Value) => pv.2.map fun _ =>
      ({ node := node, episode := e', property := pv.1, value := none,
         valid := { start := some d, stop := stop }, tx := t, ord := 0 } : Contribution)).filter
        (fun x => x.episode != e) =
    (l.filterMap fun (pv : Property × Value) => pv.2.map fun _ =>
      ({ node := node, episode := e', property := pv.1, value := none,
         valid := { start := some d, stop := stop }, tx := t, ord := 0 } : Contribution)) := by
  rw [List.filter_eq_self]
  intro x hx
  simp only [List.mem_filterMap] at hx
  obtain ⟨⟨p, v⟩, _, hv⟩ := hx
  cases v <;> simp at hv
  subst hv
  simp [he]

theorem step_without (c : Case) (e t : Nat) (s1 s2 : Stored) (tx : Tx) (hW : Without e s1 s2)
    (hwrites : ∀ ws, tx = .writes ws → ∀ w ∈ ws, w.episode = e → s1.retractedBy e t = false)
    (hends : ∀ n e' d, tx = .endValidity n e' d → e' ≠ e →
      ∀ x ∈ s1.contributions, x.node = n → counts c s1 {} t x = true → x.episode ≠ e) :
    Without e (step c s1 t tx).2 (step (c.withoutEpisode e) s2 t (tx.without e)).2 := by
  cases tx with
  | writes ws =>
    have hcond : ((ws.map fun w => if w.episode == e then { w with values := [] } else w).any
        fun w => s2.retractedBy w.episode t) = ws.any fun w => s1.retractedBy w.episode t := by
      have hpt : ∀ w ∈ ws, s2.retractedBy
          (if w.episode == e then { w with values := [] } else w).episode t =
          s1.retractedBy w.episode t := by
        intro w hw
        by_cases hwe : w.episode = e
        · simp only [hwe, beq_self_eq_true, ite_true]
          rw [retractedBy_without_self hW, hwrites ws rfl w hw hwe]
        · simp only [beq_iff_eq, hwe, ite_false]
          exact retractedBy_without hW hwe
      rw [List.any_map]
      apply Bool.eq_iff_iff.mpr
      simp only [List.any_eq_true, Function.comp_def]
      constructor
      · rintro ⟨w, hw, h⟩
        exact ⟨w, hw, by rw [← hpt w hw]; exact h⟩
      · rintro ⟨w, hw, h⟩
        exact ⟨w, hw, by rw [hpt w hw]; exact h⟩
    simp only [Tx.without, step, hcond]
    split
    · exact hW
    · refine ⟨?_, hW.2⟩
      simp only [hW.1, writeContributions_without, List.filter_append]
  | endValidity n e' d =>
    by_cases he : e' = e
    · simp only [Tx.without, he, beq_self_eq_true, ite_true, step, List.any_nil]
      simp only [Bool.false_eq_true, ite_false, writeContributions_nil, List.append_nil]
      split
      · exact hW
      · exact ⟨by rw [hW.1, List.filter_append, nulls_filter _ rfl, List.append_nil], hW.2⟩
    · have hag := node_agrees hW t n (hends n e' d rfl he)
      have hre := retractedBy_without (k := t) hW he
      simp only [Tx.without, beq_iff_eq, he, ite_false, step, hag.1, hag.2, hre]
      split
      · exact hW
      · refine ⟨?_, hW.2⟩
        rw [hW.1, List.filter_append, nulls_keep _ he]
  | retractEpisode e' =>
    by_cases he : e' = e
    · simp only [Tx.without, he, beq_self_eq_true, ite_true, step, List.any_nil]
      simp only [Bool.false_eq_true, ite_false, writeContributions_nil, List.append_nil]
      split
      · exact hW
      · exact ⟨hW.1, by rw [hW.2, List.filter_append]; simp⟩
    · have hre := retractedBy_without (k := t) hW he
      simp only [Tx.without, beq_iff_eq, he, ite_false, step, hre]
      split
      · exact hW
      · refine ⟨hW.1, ?_⟩
        rw [hW.2, List.filter_append]
        simp [he]

/-! ## The whole sequence keeps it -/

theorem without_invariant (c : Case) (r e : Nat)
    (hr : c.sequence[r]? = some (.retractEpisode e))
    (hfirst : ∀ i < r, c.sequence[i]? ≠ some (.retractEpisode e))
    (hlater : ∀ t ws, r < t → c.sequence[t]? = some (.writes ws) → ∀ w ∈ ws, w.episode ≠ e)
    (hends : ∀ t n e' d, c.sequence[t]? = some (.endValidity n e' d) → t < r → e' ≠ e →
      ∀ x ∈ (stored c).contributions, x.node = n → x.episode ≠ e) :
    ∀ t, Without e (prefixState c t) (prefixState (c.withoutEpisode e) t) ∧
      (r < t → ∃ r', r' ≤ r ∧ (e, r') ∈ (prefixState c t).retractions) := by
  intro t
  induction t with
  | zero =>
    refine ⟨?_, fun h => absurd h (Nat.not_lt_zero _)⟩
    simp [prefixState, elaborateFrom, Without]
  | succ t ih =>
    obtain ⟨hW, hJ⟩ := ih
    have hseq' : (c.withoutEpisode e).sequence[t]? = (c.sequence[t]?).map (Tx.without e) := by
      simp [Case.withoutEpisode]
    -- `e` is retracted at `t` exactly when `t` is after `r`.
    have hnotret : t ≤ r → (prefixState c t).retractedBy e t = false := by
      intro htr
      simp only [Stored.retractedBy, List.any_eq_false]
      intro y hy hcond
      simp only [Bool.and_eq_true, beq_iff_eq, decide_eq_true_eq] at hcond
      obtain ⟨hlt, hy'⟩ := prefixState_retraction c hy
      rw [hcond.1] at hy'
      exact hfirst y.2 (by omega) hy'
    have hret : r < t → (prefixState c t).retractedBy e t = true := by
      intro hrt
      obtain ⟨r', hr', hmem⟩ := hJ hrt
      simp only [Stored.retractedBy, List.any_eq_true]
      exact ⟨(e, r'), hmem, by simp; omega⟩
    cases hs : c.sequence[t]? with
    | none =>
      rw [hs] at hseq'
      rw [prefixState_none c hs, prefixState_none _ hseq']
      refine ⟨hW, fun h => hJ ?_⟩
      rcases Nat.lt_or_ge r t with h' | h'
      · exact h'
      · have : r = t := by omega
        subst this
        rw [hs] at hr
        cases hr
    | some tx =>
      rw [hs] at hseq'
      rw [prefixState_succ c hs, prefixState_succ _ hseq']
      refine ⟨step_without c e t _ _ tx hW ?_ ?_, ?_⟩
      · intro ws htx w hw hwe
        subst htx
        rcases Nat.lt_or_ge r t with h' | h'
        · exact absurd hwe (hlater t ws h' hs w hw)
        · exact hnotret h'
      · intro n e' d htx he x hx hxn hxc
        subst htx
        rcases Nat.lt_trichotomy t r with h' | h' | h'
        · exact hends t n e' d hs h' he x (prefixState_sub_stored c t x hx) hxn
        · subst h'
          rw [hs] at hr
          cases hr
        · intro hxe
          simp [counts, hxe, hret h'] at hxc
      · intro hrt
        rcases Nat.lt_or_ge r t with h' | h'
        · obtain ⟨r', hr', hmem⟩ := hJ h'
          exact ⟨r', hr', step_retractions_mono c _ t tx _ hmem⟩
        · have : r = t := by omega
          subst this
          rw [hs] at hr
          cases hr
          simp only [step]
          split
          · rename_i hcond
            simp only [Stored.retractedBy, List.any_eq_true, Bool.and_eq_true, beq_iff_eq,
              decide_eq_true_eq] at hcond
            obtain ⟨⟨e'', r''⟩, hmem, he, hlt⟩ := hcond
            simp only at he hlt
            subst he
            exact ⟨r'', by omega, hmem⟩
          · exact ⟨r, Nat.le_refl _, by simp⟩

end Gnomon
