import type { ComponentProps, ReactElement, ReactNode } from "react"
import { Button as BaseButton } from "@base-ui/react/button"
import { Switch } from "@base-ui/react/switch"
import { Tooltip } from "@base-ui/react/tooltip"
import { cva, type VariantProps } from "class-variance-authority"
import { clsx } from "clsx"
import { twMerge } from "tailwind-merge"
import { AlertCircle } from "lucide-react"

const button = cva(
  "button inline-flex shrink-0 items-center justify-center gap-2 rounded-lg font-medium disabled:cursor-default",
  {
    variants: {
      variant: {
        solid: "btn-solid",
        paper: "btn-paper",
        quiet: "btn-quiet",
        chip: "btn-chip",
      },
      size: {
        default: "h-9 px-3.5 text-[13px]",
        large: "h-11 px-5 text-sm",
        small: "h-7 px-2.5 text-xs",
        icon: "size-8",
      },
    },
    defaultVariants: { variant: "paper", size: "default" },
  },
)

export function Button({ className, size, variant, ...props }: ComponentProps<"button"> & VariantProps<typeof button>) {
  return <BaseButton type="button" className={twMerge(clsx(button({ size, variant }), className))} {...props} />
}

export function Hint({ children, text, side = "top" }: {
  children: ReactElement
  text: string
  side?: "top" | "bottom" | "right"
}) {
  return (
    <Tooltip.Root>
      <Tooltip.Trigger render={children} />
      <Tooltip.Portal>
        <Tooltip.Positioner side={side} sideOffset={8} collisionPadding={8} className="floating">
          <Tooltip.Popup className="tooltip">{text}</Tooltip.Popup>
        </Tooltip.Positioner>
      </Tooltip.Portal>
    </Tooltip.Root>
  )
}

export function Toggle({ checked, onChange, label }: {
  checked: boolean
  onChange: (value: boolean) => void
  label: string
}) {
  return (
    <label className="motion-setting inline-flex cursor-pointer items-center gap-2.5 text-[13px] font-medium">
      {label}
      <Switch.Root className="toggle" checked={checked} onCheckedChange={onChange} aria-label={label}>
        <Switch.Thumb className="toggle-thumb" />
      </Switch.Root>
    </label>
  )
}

export function ErrorMessage({ error, children }: { error: string; children?: ReactNode }) {
  return (
    <div className="error flex items-center gap-3" role="alert">
      <AlertCircle size={18} />
      <span className="min-w-0 grow">{error}</span>
      {children}
    </div>
  )
}
