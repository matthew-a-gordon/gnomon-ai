-- The gnomon-oracle executable (ADR-0031). Reads a case as JSON on stdin and writes the expected reads on
-- stdout (GnomonModel/Json.lean). Exits 1 with the error on stderr.
import GnomonModel.Json

partial def readAll (h : IO.FS.Stream) (acc : String) : IO String := do
  let line ← h.getLine
  if line.isEmpty then pure acc else readAll h (acc ++ line)

def main : IO UInt32 := do
  let input ← readAll (← IO.getStdin) ""
  match Gnomon.run input with
  | .ok j => IO.println j.compress; pure 0
  | .error e => IO.eprintln e; pure 1
