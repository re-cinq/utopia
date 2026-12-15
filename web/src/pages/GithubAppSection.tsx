import { useQuery } from "@tanstack/react-query";
import { api } from "../api";
import { fetchMe } from "../authSession";
import { S } from "../i18n";
import { Chip, SettingsCard, Skeleton, TBody, Td, Tr, Table } from "../ui";
import { QueryView } from "../ui/QueryView";
import { githubAppRows } from "./githubAppStatus";

export function GithubAppSection() {
  const me = useQuery({ queryKey: ["me"], queryFn: fetchMe });
  const status = useQuery({
    queryKey: ["githubAppStatus"],
    queryFn: api.githubAppStatus,
    enabled: !!me.data?.is_admin,
  });
  if (!me.data?.is_admin) return null;
  const text = S.settings.githubApp;

  return (
    <SettingsCard title={text.title}>
      <QueryView query={status} loading={<Skeleton className="h-5 w-64" />}>
        {(hosts) => {
          const rows = githubAppRows(hosts);
          if (rows.kind === "not-configured") return <p className="text-body text-ink-2">{text.notConfigured}</p>;
          return (
            <div className="space-y-4">
              {rows.hosts.map((host) => (
                <div key={host.host}>
                  <div className="mb-2 flex items-center justify-between gap-2">
                    <span className="text-body text-ink">{host.host}</span>
                    <a href={host.installUrl} target="_blank" rel="noopener noreferrer" className="u-link text-small">
                      {text.install}
                    </a>
                  </div>
                  {host.accounts.length === 0 ? (
                    <p className="text-small text-ink-2">{text.noAccounts}</p>
                  ) : (
                    <div className="glass rounded-panel overflow-hidden">
                      <Table>
                        <TBody>
                          {host.accounts.map((account) => (
                            <Tr key={account.key}>
                              <Td>{account.login}</Td>
                              <Td className="text-ink-2">{account.allRepositories ? text.allRepos : text.selectedRepos}</Td>
                              <Td>{account.suspended && <Chip tone="warn">{text.suspended}</Chip>}</Td>
                            </Tr>
                          ))}
                        </TBody>
                      </Table>
                    </div>
                  )}
                </div>
              ))}
            </div>
          );
        }}
      </QueryView>
    </SettingsCard>
  );
}
