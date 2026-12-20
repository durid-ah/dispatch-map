import type { ReactNode } from 'react'

export interface AppLayoutProps {
  header?: ReactNode
  banner?: ReactNode
  children: ReactNode
}

export function AppLayout({ header, banner, children }: AppLayoutProps) {
  return (
    <div className="flex flex-col h-screen w-full max-w-full overflow-hidden bg-background text-foreground">
      {header && <div className="shrink-0 z-20 min-w-0">{header}</div>}
      {banner && <div className="shrink-0 z-10 min-w-0">{banner}</div>}
      <main className="flex-1 min-h-0 min-w-0 flex overflow-hidden relative">{children}</main>
    </div>
  )
}
