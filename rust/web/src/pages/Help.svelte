<script lang="ts">
  import Button from '../components/Button.svelte';
  import Icon from '../components/Icon.svelte';
  import PageHeader from '../components/PageHeader.svelte';
  import ConnectionHelp from '../components/help/ConnectionHelp.svelte';
  import SupportBundlePanel from '../components/help/SupportBundlePanel.svelte';
  import LogAnalysisPanel from '../components/maintenance/LogAnalysisPanel.svelte';
  import Section from '../components/maintenance/Section.svelte';
  import { session } from '../lib/session.svelte';
</script>

<!-- Help (/help; /maintenance before): connecting, what the log says went wrong, and the support bundle.
     Restart, displays, the Windows session, co-op and crash reports are on Troubleshoot, under Advanced. -->
<div class="page">
  <PageHeader title="Help" subtitle="Connection, log findings and the support bundle.">
    {#snippet actions()}<Button href="/troubleshoot" icon="maintenance">Troubleshoot</Button>{/snippet}
  </PageHeader>
  <Section title="Connect a device" anchor="connect" quiet>
    <ConnectionHelp metadata={session.metadata} />
  </Section>
  <Section title="Log analysis" anchor="log-analysis" quiet>
    <LogAnalysisPanel />
  </Section>
  <Section title="Support bundle" anchor="support" quiet>
    <SupportBundlePanel />
  </Section>
  <footer class="about-footer">
    <span>Rubylight{#if session.metadata?.version}{' '}<span class="num">{session.metadata.version}</span>{/if} · GPL-3.0</span>
    <span class="about-links">
      <a href="https://github.com/RamazanKara/Rubylight" target="_blank" rel="noopener noreferrer">GitHub<Icon name="external" size={14} /></a>
      <a href="https://buymeacoffee.com/RamazanKara" target="_blank" rel="noopener noreferrer">Support development<Icon name="external" size={14} /></a>
    </span>
  </footer>
</div>

<style>
  .page {
    display: grid;
    gap: var(--space-4);
    min-width: 0;
  }
  .about-footer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2) var(--space-4);
    padding-top: var(--space-3);
    border-top: 1px solid var(--line);
    color: var(--muted);
    font-size: var(--text-sm);
  }
  .about-links {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0 var(--space-4);
  }
  .about-links a {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    min-height: var(--control-height);
    color: var(--ink-2);
    text-decoration: none;
    transition: color var(--duration-fast);
  }
  .about-links a:hover {
    color: var(--ink);
    text-decoration: underline;
  }
</style>
