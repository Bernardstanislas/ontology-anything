#!/usr/bin/env python3
"""Offline stand-in for a model that marks corrected and withdrawn facts (protocol 1).

It reads `current_only.txt`: order A-17 was first said to be placed by Ann Park and then
corrected to Ben Cho, so the Ann Park edge is `superseded`; order B-02 was withdrawn, so
the order is `retracted` and its PLACED_BY edge to Carl Diaz ends at a retracted entity.
"""
import json
import sys

req = json.load(sys.stdin)
text = req["chunks"][0]["text"]


def ent(i, ty, name, **extra):
    return {"id": i, "type": ty, "properties": {"name": name}, "chunk_id": 0, "evidence": name, **extra}


def rel(s, t, quote, **extra):
    return {"type": "PLACED_BY", "source_id": s, "target_id": t, "chunk_id": 0, "evidence": quote, **extra}


out = {
    "entities": [
        ent("a17", "Order", "A-17"),
        ent("ann", "Customer", "Ann Park"),
        ent("ben", "Customer", "Ben Cho"),
        ent("b02", "Order", "B-02", status="retracted", retracted_reason="it was a duplicate"),
        ent("carl", "Customer", "Carl Diaz"),
    ],
    "relations": [
        rel("a17", "ann", "Order A-17 was placed by Ann Park", status="superseded"),
        rel("a17", "ben", "order A-17 was placed by Ben Cho"),
        rel("b02", "carl", "Order B-02 was placed by Carl Diaz"),
    ],
    "meta": {"model_used": "fixture", "ai_calls": 1},
}
assert all(e["evidence"] in text for e in out["entities"] + out["relations"])
json.dump(out, sys.stdout)
