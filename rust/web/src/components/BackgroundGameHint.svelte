<script lang="ts">
  import { settingLink } from '../lib/quick-switch';
  import { link } from '../lib/router.svelte';
</script>

Workstation is the default. If Rubylight can’t isolate the game in a separate Windows session, the game stays closed.
For supported games, select Co-op helper in <a href={settingLink('background_mode')} use:link>Background game mode</a> and save.
The helper accepts controllers only and blocks games with anti-cheat.
