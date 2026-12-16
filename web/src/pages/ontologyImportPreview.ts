import type { PlannedItem } from "../api";
import { S } from "../i18n";

/** Where one attribute goes: the key + why it differs from what the file says */
export interface AttributeDetail {
  key: string;
  reason: string;
}

/** The explanation of an attribute that **differs from what the file says**.
 *
 * The server has already worked out the reason (`AttrNote`); this only lays it out. When the preview gives only a
 * number (“3 skipped”), a person does not know where to change the ontology: no domain, a domain not in this base, a range
 * that cannot be used, three different places to change
 *
 * Built as the file says (`datatype`) and “no range written, built as text” (`no_range`) both match what the file
 * says, so there is nothing to point out */
export function attributeDetails(items: PlannedItem[]): AttributeDetail[] {
  return items.flatMap((i) => {
    const outcome = i.attr?.outcome;
    if (!outcome) return [];
    if (outcome === "datatype" || outcome === "no_range") return [];
    const reason = S.ontology.importAttrOutcome[outcome] ?? outcome;
    return [
      {
        key: i.key,
        reason: i.attr?.detail ? `${reason} (${i.attr.detail})` : reason,
      },
    ];
  });
}
