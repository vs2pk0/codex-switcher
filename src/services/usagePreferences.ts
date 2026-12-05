import { ref, watch } from "vue";
import { normalizeTokenDisplayUnit, type TokenDisplayUnit } from "../usageDisplay";

export function useTokenDisplayUnit(storageKey: string, fallback: TokenDisplayUnit) {
  const unit = ref(fallback);
  try {
    unit.value = normalizeTokenDisplayUnit(localStorage.getItem(storageKey), fallback);
  } catch {
    // The in-memory selection still works when storage is unavailable.
  }
  watch(unit, (value) => {
    try {
      localStorage.setItem(storageKey, value);
    } catch {
      // Keep the selection for this session.
    }
  });
  return unit;
}
