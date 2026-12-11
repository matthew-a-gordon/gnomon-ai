#!/usr/bin/env bash
# Prints the axioms that each theorem of the Lean reference model rests on, and
# fails when one rests on any axiom beyond Lean's standard three: propext,
# Classical.choice and Quot.sound (ADR-0031). A `sorry` shows up here as
# sorryAx, so this fails on one even where the build only warns.
#
#   scripts/check-lean-axioms.sh
#
# Run it after `lake build` in lean/. The `#print axioms` commands go in a
# scratch file outside the checkout, so nothing is written under lean/. A new
# theorem in lean/GnomonModel/Theorems.lean goes into THEOREMS.
set -euo pipefail
cd "$(dirname "$0")/../lean"

THEOREMS=(
  Gnomon.retract_episode_reads_as_erasure                        # T1
  Gnomon.lower_authority_end_of_validity_never_ends_higher_value # T2
  Gnomon.held_end_of_validity_takes_effect_after_erasure         # T3
  Gnomon.erasures_commute                                        # T4
  Gnomon.retract_episode_reads_as_never_existed                  # T1b
)
ALLOWED=(propext Classical.choice Quot.sound)

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

{
  echo "import GnomonModel"
  printf '#print axioms %s\n' "${THEOREMS[@]}"
} >"$work/axioms.lean"

# lean exits non-zero on an unknown name, so a renamed theorem fails here.
output="$(lake env lean "$work/axioms.lean")"
echo "$output"

# Lean wraps a long list of axioms over several lines.
flat="$(tr '\n' ' ' <<<"$output" | tr -s ' ')"

status=0
for theorem in "${THEOREMS[@]}"; do
  if grep -qF "'$theorem' does not depend on any axioms" <<<"$flat"; then
    continue
  fi
  pattern="'${theorem//./\\.}' depends on axioms: \\[[^]]*\\]"
  axioms="$(grep -o "$pattern" <<<"$flat" | sed 's/.*\[\(.*\)\]/\1/' | tr -d ' ' | tr ',' ' ')"
  if [ -z "$axioms" ]; then
    echo "check-lean-axioms: no axioms printed for $theorem" >&2
    status=1
  fi
  for axiom in $axioms; do
    case " ${ALLOWED[*]} " in
    *" $axiom "*) ;;
    *)
      echo "check-lean-axioms: $theorem rests on $axiom, which is not one of ${ALLOWED[*]}" >&2
      status=1
      ;;
    esac
  done
done

exit "$status"
