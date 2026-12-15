import type { ReactNode } from "react";
import { S } from "../i18n";
import { LinkButton, useAwaitedAction } from "../ui";

export function RemoveNameConfirm({
  armed,
  pending,
  armedClassName,
  idleClassName,
  ariaLabel,
  extra,
  onArm,
  onCancel,
  onConfirm,
}: {
  armed: boolean;
  pending: boolean;
  armedClassName?: string;
  idleClassName?: string;
  ariaLabel?: string;
  extra?: ReactNode;
  onArm: () => void;
  onCancel: () => void;
  onConfirm: () => void | Promise<unknown>;
}) {
  const confirming = useAwaitedAction(onCancel);
  if (!armed) {
    return (
      <LinkButton
        className={idleClassName}
        aria-label={ariaLabel}
        disabled={pending}
        onClick={onArm}
      >
        {S.graph.removeName}
      </LinkButton>
    );
  }
  return (
    <span className={armedClassName}>
      <span className="text-ink-2">{S.graph.removeNameAsk}</span>
      <LinkButton onClick={onCancel}>{S.graph.removeNameCancel}</LinkButton>
      <LinkButton className="text-danger" busy={pending || confirming.pending} onClick={() => confirming.run(onConfirm)}>
        {S.graph.removeNameGo}
      </LinkButton>
      {extra}
    </span>
  );
}
