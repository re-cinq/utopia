import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";
import { ExternalLink } from "lucide-react";
import { Link } from "@tanstack/react-router";
import type { NameEvidence } from "../api";
import { quoteParam } from "../quotes";

export function SourceQuote({ kbId, source }: { kbId: string; source: NameEvidence }) {
  return (
    <>
      <div className="italic text-ink">
        “
        <Markdown
          remarkPlugins={[remarkGfm]}
          allowedElements={["p", "strong", "em", "code", "del"]}
          unwrapDisallowed
          components={{ p: ({ children }) => <span>{children}</span> }}
        >
          {source.quote}
        </Markdown>
        ”
      </div>
      <Link
        to="/kb/$kbId/doc/$docId"
        params={{ kbId, docId: source.document_id }}
        search={{ chunk: source.chunk_id, quote: quoteParam(source.quote) }}
        className="u-hover-ink mt-2 inline-flex min-w-0 items-center gap-1 text-fine text-ink-2"
      >
        <span className="truncate">{source.filename}</span>
        <ExternalLink size={11} className="shrink-0" />
      </Link>
    </>
  );
}
