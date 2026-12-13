# RC-068 · The ontology agent waits while people have its proposals to decide

> re:cinq fork only. Status: proposed 2026-12-13. Upstream: not yet proposed.

## Context

The ontology agent (0061) proposes classes and properties for phrases and category words alignment left unbound.
It runs after an alignment round that leaves at least 20 shapes unbound, when a competency question is accepted,
and as its own continuation while shapes remain (120 per round). Its proposals wait in `ontology_proposals` for a
person to adopt or reject them.

Measured on the internal cluster on 2026-12-12: 36,791 agent proposals are open across 22 bases (9,558 on
re-cinq/lore-security, 8,501 on re-cinq/Otto), and none was ever adopted or rejected. In the last 24 hours the agent
ran 483 times and looked at about 48,000 more shapes. Comparing model cost with the work done per hour, it cost roughly $20 a day: proposals nobody
reads.

## Decision

**While a base has 200 or more open proposals made by the agent, a run of the agent asks the model nothing and
writes nothing** (`OPEN_PROPOSALS_LIMIT`, checked at the start of `propose_locked`). It logs that it waits. Once
people have decided enough of them to bring the count under 200, the next trigger runs the agent as before.

Proposals made by `suggest`, and proposals already adopted or rejected, do not count.

While the base is at the limit, `POST /kbs/{id}/ontology/propose` (the "Ask the agent" button) queues nothing and answers
409 with the code `proposals_waiting`, so the page tells the person to decide the open proposals first instead of
showing the agent at work.

## Consequences

- On a base where nobody reviews proposals, the agent stops after its first 200. A base whose people work through
  them keeps getting new ones.
- A round already running may finish above the limit by what it proposes in that round.
- The check covers all triggers, an accepted question included: a person who wants new proposals decides some of
  the open ones first.

## Tests

- `a_base_with_200_open_agent_proposals_asks_the_model_nothing_until_one_is_decided`
  (crates/utopia-server/src/ontology_agent_tests.rs).

## Not decided here

- What to do with the open proposals already there. They stay open.
- A limit per kind of proposal, or one a base can set.
