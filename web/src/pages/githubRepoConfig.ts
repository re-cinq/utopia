import type { SourceView } from "../api";

/** Splits a comma-separated glob into a list. Leave it empty to give undefined: the key does not appear in the JSON, and the backend filters by its default rules */
export const globList = (value: string) => {
  // A glob's [,] can match a comma in a file name, so splitting the list must not split a character class too.
  // A ] in the first position of a class (or first after !) is a literal character; only a later ] closes it.
  const parts: string[] = [];
  let start = 0;
  let characterClass = -1;
  for (let i = 0; i < value.length; i++) {
    if (value[i] === "[" && characterClass < 0) characterClass = i;
    else if (value[i] === "]" && characterClass >= 0 &&
      i > characterClass + (value[characterClass + 1] === "!" ? 2 : 1)) {
      characterClass = -1;
    } else if (value[i] === "," && characterClass < 0) {
      parts.push(value.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(value.slice(start));
  const list = parts.map((g) => g.trim()).filter(Boolean);
  return list.length ? list : undefined;
};

/** The config submitted when editing a github_repo / gitlab_repo source. Saving replaces the whole thing, so keys not shown in the form
 *  (such as `max_file_bytes`) are carried back unchanged from the stored copy; leaving the token empty sends none, and the backend keeps the original value.
 *  GitLab stores the project path in `project`, GitHub stores it in `repo` */
export function githubRepoConfig(
  saved: NonNullable<SourceView["config"]>,
  form: { repo: string; authHeader: string; include: string; exclude: string; host?: string; clearToken?: boolean },
  key: "repo" | "project" = "repo",
) {
  const { host: _savedHost, ...kept } = saved;
  return {
    ...kept,
    [key]: form.repo.trim(),
    ...(key === "repo" ? githubHost(form.host ?? "") : {}),
    ...(form.clearToken
      ? { auth_header: null }
      : form.authHeader.trim() ? { auth_header: form.authHeader.trim() } : {}),
    include: globList(form.include),
    exclude: globList(form.exclude),
  };
}

export const githubHost = (host: string): { host?: string } =>
  host.trim() ? { host: host.trim() } : {};
