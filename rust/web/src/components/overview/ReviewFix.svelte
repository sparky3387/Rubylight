<script lang="ts">
  import { onDestroy } from 'svelte';
  import type { PowerStatus } from '../../lib/api';
  import { confirm, notify } from '../../lib/feedback.svelte';
  import { applyFix, fixes } from '../../lib/host-fixes.svelte';
  import type { Check } from '../../lib/host-readiness';
  import { session } from '../../lib/session.svelte';
  import Button from '../Button.svelte';

  let { check, primary = false, onfixed, onrecheck }: {
    check: Check;
    primary?: boolean;
    onfixed?: (next: PowerStatus | null) => void;
    onrecheck: () => void;
  } = $props();

  let mounted = true;
  onDestroy(() => { mounted = false; });

  // Capture the proposed change on the click. A newer check must never silently
  // substitute a different display setting or a new set of network adapters.
  async function review() {
    const proposed = check;
    const fix = proposed.fix;
    if (!fix || fixes.running) return;
    const wake = fix.kind === 'wake';
    const ok = await confirm({
      title: wake ? 'Turn on wake from a device?' : `${fix.label}?`,
      message: wake
        ? `The network adapter will restart. This can briefly interrupt connections to this PC. ${fix.changes.join(' ')}`
        : `${fix.done} This changes the saved display setting for this PC.`,
      confirm: wake ? 'Turn on wake' : fix.label,
    });
    if (!ok) return;
    if (!mounted || proposed !== check) {
      notify('PC checks changed. Review them again before applying a change.', 'warn');
      return;
    }
    const before = session.metadata;
    await applyFix(proposed, (power) => {
      // applyFix refreshes the status after a write. If that read failed,
      // retry only the read so an old fix can't look like a new recommendation.
      if (wake ? !power : before === session.metadata) {
        if (mounted) onrecheck();
      } else {
        onfixed?.(power);
      }
    });
  }
</script>

{#if check.fix}
  <Button
    size={primary ? 'md' : 'sm'}
    variant={primary ? 'primary' : 'secondary'}
    busy={fixes.running === check.id}
    disabled={Boolean(fixes.running)}
    onclick={review}
  >
    {check.fix.kind === 'wake' ? 'Turn on wake' : check.fix.label}
  </Button>
{/if}
