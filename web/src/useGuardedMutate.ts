/* A `mutate` that ignores calls while an earlier one is still in flight. `isPending` only turns true after a render,
   so a double click would otherwise send the request twice; the ref flips at once. */
import { useRef } from "react";
import type { UseMutationResult } from "@tanstack/react-query";

export function useGuardedMutate<Data, MutationError, Variables, Context>(
  mutation: UseMutationResult<Data, MutationError, Variables, Context>,
): (variables: Variables) => void {
  const inFlight = useRef(false);
  return (variables) => {
    if (inFlight.current) return;
    inFlight.current = true;
    mutation.mutate(variables, { onSettled: () => { inFlight.current = false; } });
  };
}
