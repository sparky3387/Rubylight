// Standalone Browser Workstation entry point (/work/): built by vite.work.config.ts
// into dist/work. Carries nothing of the admin console, /play/ or /guest/.
import { mount } from 'svelte';
import '../styles/tokens.css';
import '../styles/base.css';
import '../styles/forms.css';
import Work from './Work.svelte';

const target = document.getElementById('app');
if (!target) throw new Error('missing #app');
export default mount(Work, { target });
