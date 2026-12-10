import { ExternalLink } from "lucide-react";
import { Link } from "@tanstack/react-router";
import type { Evidence } from "../api";
import { S } from "../i18n";
import { originHint, originLabel } from "../origin";

/** One evidence card: quote + jump to source + version/source badge + confidence and correction notes.
 *
 *  Extracted from EvidenceList on the graph page (Graph.tsx); instance provenance on the ontology page reuses the same shell.
 *  The card itself is not a link: to read the source, the jump sits in the small badge at the end, and only clicking it navigates.
 *  The only thing that responds is that badge, which has its own `u-hover-ink` */
export function EvidenceCard({
  kbId,
  fact,
  evidence,
}: {
  kbId: string;
  fact: { id: string; corrected: boolean; confidence: number; predicate_key: string | null };
  evidence: Evidence;
}) {
  const ev = evidence;
  return (
    <div className="rounded-cell bg-surface px-2 py-2 text-small text-ink-2">
      {/* The predicate the source used, written only when it differs from the one shown on the fact row */}
      {ev.proposed_predicate && ev.proposed_predicate !== fact.predicate_key && (
        <div className="mb-1 text-fine text-ink-2">
          {S.graph.proposedPredicate(ev.proposed_predicate)}
        </div>
      )}
      {/* Not truncated: jumping to the document page is not the only way to see it all; this level is expanded precisely to be read */}
      <div className="whitespace-pre-wrap italic text-ink">
        {ev.quote ? `“${ev.quote}”` : S.graph.noQuote}
      </div>
      <div className="mt-2 flex items-center gap-2">
        <Link
          to="/kb/$kbId/doc/$docId"
          params={{ kbId, docId: ev.document_id }}
          search={{ chunk: ev.chunk_id }}
          className="u-hover-ink inline-flex min-w-0 items-center gap-1 text-fine text-ink-2"
          title={S.graph.openInDoc}
        >
          <span className="truncate">{S.graph.sectionRef(ev.filename, ev.seq + 1)}</span>
          <ExternalLink size={11} className="shrink-0" />
        </Link>
        {originLabel(ev.origin, ev.anchor) && (
          <span
            className="shrink-0 text-fine text-ink-2"
            title={originHint(ev.origin, ev.origin_model)}
          >
            {originLabel(ev.origin, ev.anchor)}
          </span>
        )}
        {ev.stale && (
          <span
            className="u-num shrink-0 text-fine text-ink-2"
            title={S.graph.staleEvidenceHint}
          >
            {S.graph.fromVersion(ev.doc_version)}
          </span>
        )}
        {ev.document_deleted && (
          <span
            className="shrink-0 text-fine text-contest"
            title={S.graph.sourceDeletedHint}
          >
            {S.graph.sourceDeleted}
          </span>
        )}
      </div>
      {fact.corrected && <p className="text-fine text-ink-2">{S.graph.correctedHint}</p>}
      {fact.confidence < 0.75 && (
        <p className="text-fine text-warn">
          {Math.round(fact.confidence * 100)}% {S.graph.confidence}
        </p>
      )}
    </div>
  );
}
