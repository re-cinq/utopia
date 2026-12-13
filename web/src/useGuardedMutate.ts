/* A `mutate` that ignores a call while an earlier call with the same key is still in flight, so one row's double click
   sends one request while another row stays free to act. `isPending` only turns true after a render; the ref flips at
   once. Without `keyOf`, every call shares one key and the whole action is guarded. */
import { useRef } from "react";
import type { UseMutationResult } from "@tanstack/react-query";

const SHARED_KEY = "";

export function useGuardedMutate<Data, MutationError, Variables, Context>(
  mutation: UseMutationResult<Data, MutationError, Variables, Context>,
  keyOf: (variables: Variables) => string = () => SHARED_KEY,
): (variables: Variables) => void {
  const inFlightKeys = useRef(new Set<string>());
  return (variables) => {
    const key = keyOf(variables);
    if (inFlightKeys.current.has(key)) return;
    inFlightKeys.current.add(key);
    mutation.mutate(variables, { onSettled: () => { inFlightKeys.current.delete(key); } });
  };
}
