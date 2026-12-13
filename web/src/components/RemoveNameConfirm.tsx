import { S } from "../i18n";
import { LinkButton } from "../ui";

export function RemoveNameConfirm({
  armed,
  pending,
  armedClassName,
  idleClassName,
  onArm,
  onCancel,
  onConfirm,
}: {
  armed: boolean;
  pending: boolean;
  armedClassName?: string;
  idleClassName?: string;
  onArm: () => void;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  if (!armed) {
    return (
      <LinkButton className={idleClassName} disabled={pending} onClick={onArm}>
        {S.graph.removeName}
      </LinkButton>
    );
  }
  return (
    <span className={armedClassName}>
      <span className="text-ink-2">{S.graph.removeNameAsk}</span>
      <LinkButton onClick={onCancel}>{S.graph.removeNameCancel}</LinkButton>
      <LinkButton className="text-danger" disabled={pending} onClick={onConfirm}>
        {S.graph.removeNameGo}
      </LinkButton>
    </span>
  );
}
