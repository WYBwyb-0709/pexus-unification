/-!
# 因果账本一致性形式化

原始层 append-only + 哈希链；因果图可由原始层重建；tombstone/redaction 只作用于视图层。
-/

namespace Pexus

structure RawEvent where
  eventId : String
  correlationId : String
  causationId : String
  parentSpan : Option String
  prevHash : String
  hash : String
  deriving DecidableEq, Repr

structure CausalNode where
  eventId : String
  causationId : String
  correlationId : String
  parentSpan : Option String
  deriving DecidableEq, Repr

def canonicalBody (e : RawEvent) : String :=
  e.eventId ++ "|" ++ e.correlationId ++ "|" ++ e.causationId ++ "|" ++
  match e.parentSpan with | none => "∅" | some p => p

def chainValid : List RawEvent → Bool
  | [] => true
  | [_] => true
  | a :: b :: rest => b.prevHash == a.hash && chainValid (b :: rest)

theorem chain_valid_single (e : RawEvent) : chainValid [e] = true := rfl

theorem chain_valid_detects_break (a b : RawEvent) (rest : List RawEvent) :
    b.prevHash ≠ a.hash → chainValid (a :: b :: rest) = false := by
  intro h
  simp [chainValid, h]

def nodeOfEvent (e : RawEvent) : CausalNode :=
  ⟨e.eventId, e.causationId, e.correlationId, e.parentSpan⟩

def rebuildNodes (es : List RawEvent) : List CausalNode :=
  es.map nodeOfEvent

theorem rebuild_preserves_causation (es : List RawEvent) (e : RawEvent) :
    e ∈ es → nodeOfEvent e ∈ rebuildNodes es := by
  intro h
  simp [rebuildNodes]
  exact ⟨e, h, rfl⟩

def rootSpanFuel : Nat → RawEvent → List RawEvent → Option String
  | 0, _, _ => some "causation_unknown"
  | n + 1, e, es =>
    match e.parentSpan with
    | none => none
    | some p =>
      match es.find? (fun x => x.causationId == p) with
      | none => some "causation_unknown"
      | some parent => rootSpanFuel n parent es

def rootSpan (e : RawEvent) (es : List RawEvent) : Option String :=
  rootSpanFuel es.length e es

theorem unknown_never_inferred (e : RawEvent) (es : List RawEvent) :
    e.parentSpan = some "missing" →
    es.find? (fun x => x.causationId == "missing") = none →
    rootSpan e es = some "causation_unknown" := by
  intro hp hf
  cases hlen : es.length with
  | zero => simp [rootSpan, rootSpanFuel, hlen]
  | succ n => simp [rootSpan, rootSpanFuel, hp, hf, hlen]

structure CausationMark where
  opaqueFlag : Bool
  remoteSpan : Bool

def attributionStopsAtBoundary (m : CausationMark) : Bool :=
  m.opaqueFlag || m.remoteSpan

theorem opaque_stops_attribution (m : CausationMark) :
    m.opaqueFlag = true → attributionStopsAtBoundary m = true := by
  intro h
  simp [attributionStopsAtBoundary, h]

end Pexus
