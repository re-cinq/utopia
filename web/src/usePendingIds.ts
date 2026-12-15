/* Ids of the rows whose mutation is in flight, read from the mutation cache by `mutationKey`.
   Unlike `mutation.isPending && mutation.variables?.id === id`, which only sees the latest call, every call in flight keeps its own row busy. */
import { useMutationState, type QueryKey } from "@tanstack/react-query";

export function usePendingIds<Variables = { id: string }>(
  mutationKey: QueryKey,
  selectId: (variables: Variables) => string = (variables) => (variables as { id: string }).id,
): Set<string> {
  const pendingIds = useMutationState({
    filters: { mutationKey, status: "pending" },
    select: (mutation) => selectId(mutation.state.variables as Variables),
  });
  return new Set(pendingIds);
}

export function usePressedAction<Variables, Action extends string>(
  mutationKey: QueryKey,
  select: (variables: Variables) => { id: string; action: Action },
): (id: string) => Action | undefined {
  const pressed = useMutationState({
    filters: { mutationKey, status: "pending" },
    select: (mutation) => select(mutation.state.variables as Variables),
  });
  return (id) => pressed.find((press) => press.id === id)?.action;
}
