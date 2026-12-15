import { useQueryClient } from "@tanstack/react-query";
import { S } from "../i18n";
import { useKb } from "../kb";
import { Spinner } from "../ui";
import { QueryError } from "../ui/QueryView";

export function KbLoading() {
  return (
    <div role="status" className="grid h-full place-items-center">
      <Spinner size={28} label={S.nav.loading} />
    </div>
  );
}

export function KbPending() {
  const { settled } = useKb();
  const queryClient = useQueryClient();
  if (!settled) return <KbLoading />;
  return (
    <div className="grid h-full place-items-center">
      <QueryError
        onRetry={() => {
          void queryClient.invalidateQueries({ queryKey: ["workspaces"] });
          void queryClient.invalidateQueries({ queryKey: ["kbs"] });
        }}
      />
    </div>
  );
}
