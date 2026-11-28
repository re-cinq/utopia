import type { SourceView } from "../api";

/** Splits a comma-separated glob into a list. Leave it empty to give undefined: the key does not appear in the JSON, and the backend filters by its default rules */
export const globList = (value: string) => {
  // glob 的 [,] 能匹配文件名里的逗号；拆列表时不能把字符组也拆开。
  // ] 在组的第一位（或 ! 后第一位）是字面字符，后一个 ] 才闭合。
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
  form: { repo: string; authHeader: string; include: string; exclude: string },
  key: "repo" | "project" = "repo",
) {
  return {
    ...saved,
    [key]: form.repo.trim(),
    ...(form.authHeader.trim() ? { auth_header: form.authHeader.trim() } : {}),
    include: globList(form.include),
    exclude: globList(form.exclude),
  };
}
