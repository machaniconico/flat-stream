import { useLayoutEffect, useRef, type ComponentProps } from "react";

// Assign the DOM property so React never mirrors credentials into a value attribute.
export function PrivateInput({ value, ...props }: Omit<ComponentProps<"input">, "value" | "ref"> & { value: string }) {
  const ref = useRef<HTMLInputElement>(null);
  useLayoutEffect(() => {
    if (ref.current && ref.current.value !== value) ref.current.value = value;
  }, [value]);
  return <input {...props} ref={ref} autoComplete="off" spellCheck={false} />;
}
