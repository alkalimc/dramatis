import type { ComponentPropsWithoutRef } from "react";

type SwitchProps = Omit<ComponentPropsWithoutRef<"input">, "type" | "role" | "onChange"> & {
  checked: boolean;
  onChange: (checked: boolean) => void;
};
export function Switch({ onChange, ...props }: SwitchProps) {
  return <input type="checkbox" role="switch" {...props} onChange={(e) => onChange(e.target.checked)} />;
}
