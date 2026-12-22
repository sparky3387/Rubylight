<script lang="ts">
  // A paper-cut mountain range for the idle monitor. No network request or game art.
  const id = $props.id();
</script>

<svg viewBox="0 0 504 239" preserveAspectRatio="xMidYMid slice" aria-hidden="true">
  <defs>
    <linearGradient id="{id}-sky" x1="0.28" y1="0.88" x2="0.48" y2="0">
      <stop stop-color="var(--media-dawn)" />
      <stop offset=".54" stop-color="var(--media-peach)" />
      <stop offset="1" stop-color="var(--media-rose)" />
    </linearGradient>
    <linearGradient id="{id}-peak" x2="0.18" y2="1">
      <stop stop-color="var(--media-rose)" />
      <stop offset="1" stop-color="var(--media-wine)" />
    </linearGradient>
    <linearGradient id="{id}-water" x1="0.2" y1="0" x2="0.9" y2="1">
      <stop stop-color="var(--media-dawn)" />
      <stop offset=".45" stop-color="var(--media-peach)" />
      <stop offset="1" stop-color="var(--media-wine)" />
    </linearGradient>
  </defs>
  <rect width="504" height="239" fill="url(#{id}-sky)" />
  <circle cx="318" cy="93" r="44" fill="var(--media-dawn)" />
  <path d="M0 64 84 89 117 79 168 111 214 90 233 100 252 96 304 123 385 97 405 101 504 83V171H0Z"
    fill="var(--media-rose)" opacity=".55" />
  <path d="M0 102 27 81 53 89 130 40 170 76 189 82 245 126 271 131 307 165H0Z" fill="url(#{id}-peak)" />
  <path d="m130 40 40 36 19 6 56 44-69-27 4 8-42-31 13 3-30-13 8-13-33 25Z"
    fill="var(--media-peach)" opacity=".85" />
  <path d="m130 40 40 36-32-14 3 6-14-12-32 19Z" fill="var(--media-dawn)" opacity=".85" />
  <path d="M504 38 448 75 413 74 357 127 323 139 284 169H504Z" fill="url(#{id}-peak)" />
  <path d="m413 74-56 53-34 12 40-5 30-27-7 12Z" fill="var(--media-peach)" opacity=".84" />
  <path d="M0 74 60 124 86 110 192 155 258 158 277 177H0ZM504 93 465 100 412 136 386 134 342 156 295 165 274 176H504Z"
    fill="var(--media-wine)" />
  <path d="M0 170H504V239H0Z" fill="url(#{id}-water)" />
  <path d="M248 176h98l-57 2ZM214 181h76l-53 2ZM295 186h55l-46 2ZM144 192h149l-111 2ZM225 198h122l-96 2ZM198 206h94l-70 2ZM283 215h87l-85 1Z"
    fill="var(--media-dawn)" opacity=".72" />
  <path d="M0 105 85 155 115 148 157 160 185 170 245 176 168 179 110 194 171 207 231 239H0ZM504 104 454 141 410 151 390 163 335 173 401 174 423 185 378 195 452 205 504 223Z"
    fill="var(--media-plum)" />
  <path d="M0 151 89 180 136 210 184 218 206 239H0ZM504 160 465 192 426 202 386 225 307 239H504Z"
    fill="var(--media-bg)" opacity=".85" />
  <g fill="none" stroke="var(--media-wine)" stroke-width="1.5" stroke-linecap="round">
    <path d="M213 43q7-1 11 4 3-6 10-7M236 55q4-1 7 2 3-4 7-5M196 58q4 0 6 3 3-4 6-4" />
  </g>
</svg>

<style>
  svg { position: absolute; inset: 0; width: 100%; height: 100%; }
</style>
