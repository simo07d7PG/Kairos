// Kairos's mark: the day as a ring, and the moment as a point on it, on a 쪽빛 tile. Also the
// seal that marks an answered request, so a resolved card reads at a glance.

export function Mark({ size = 32, className = "" }: { size?: number; className?: string }) {
  return (
    <svg className={`k-mark ${className}`} width={size} height={size} viewBox="0 0 48 48" aria-hidden="true" focusable="false">
      <rect width="48" height="48" rx="13.5" fill="var(--mark)" />
      <circle
        cx="24"
        cy="24"
        r="11"
        transform="rotate(-3 24 24)"
        fill="none"
        stroke="var(--on-mark)"
        strokeWidth="3.2"
        strokeLinecap="round"
        strokeDasharray="52 17.1"
      />
      <circle cx="32.2" cy="15.8" r="3.4" fill="var(--spark)" />
    </svg>
  );
}

/** A stamp for an answered request: 허용, 결정, 확인; `muted` for a refusal or a skip. */
export function Seal({ label, muted = false }: { label: string; muted?: boolean }) {
  return (
    <span className={`k-seal ${muted ? "is-muted" : ""}`} aria-hidden="true">
      {label}
    </span>
  );
}
