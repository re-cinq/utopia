-- re:cinq fork only (RE-CINQ.md: fork migrations are numbered from 9000 and idempotent). RC-070 decision 5.
--
-- RC-066 closed pairs as `kept` with the reason `identity_name` without a person looking. RC-070 pairs them for a reason, so they go back to
-- the queue as `pending`: `contains|<shorter name>` when one name contains the other, else `name_vector|<score>`. The rule's ledger decision
-- becomes `superseded`. A pair a person kept (decided_by set) stays. A pair whose two entities already have a pending review is skipped (one
-- pending review per pair), and so is its ledger row, because both updates use the same set of reviews.
WITH reopenable AS (
    SELECT DISTINCT ON (r.kb_id, least(r.left_id, r.right_id), greatest(r.left_id, r.right_id))
           r.id,
           CASE
               WHEN strpos(lower(rn.canonical_name), lower(ln.canonical_name)) > 0 THEN 'contains|' || ln.canonical_name
               WHEN strpos(lower(ln.canonical_name), lower(rn.canonical_name)) > 0 THEN 'contains|' || rn.canonical_name
               ELSE 'name_vector|' || to_char(r.score, 'FM0.00')
           END AS new_reason
      FROM resolution_reviews r
      JOIN entities ln ON ln.id = r.left_id
      JOIN entities rn ON rn.id = r.right_id
     WHERE r.status = 'kept' AND r.reason = 'identity_name' AND r.decided_by IS NULL
       AND NOT EXISTS (
           SELECT 1 FROM resolution_reviews open
            WHERE open.status = 'pending' AND open.kb_id = r.kb_id
              AND least(open.left_id, open.right_id) = least(r.left_id, r.right_id)
              AND greatest(open.left_id, open.right_id) = greatest(r.left_id, r.right_id))
     ORDER BY r.kb_id, least(r.left_id, r.right_id), greatest(r.left_id, r.right_id), r.created_at
),
reopened AS (
    UPDATE resolution_reviews r
       SET status = 'pending', decided_at = NULL, reason = reopenable.new_reason
      FROM reopenable
     WHERE r.id = reopenable.id
 RETURNING r.id
)
UPDATE agent_decisions d
   SET status = 'superseded', decided_at = now()
  FROM reopened
 WHERE d.target_kind = 'review' AND d.target_id = reopened.id AND d.action = 'keep' AND d.status = 'applied';
