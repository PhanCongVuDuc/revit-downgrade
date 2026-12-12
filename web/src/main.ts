import '@sonny/ui/tokens.css';
import '@/shared/styles/tokens.css';
import '@/shared/styles/base.css';

import { createRevitDowngradeApp } from '@/app/createApp';

// Keep data-mode in sync with system preference so @sonny/ui tokens switch cleanly between light and dark.
const darkQuery = window.matchMedia('(prefers-color-scheme: dark)');
const applyColorMode = (isDark: boolean) => {
  document.documentElement.dataset.mode = isDark ? 'dark' : 'light';
};
applyColorMode(darkQuery.matches);
darkQuery.addEventListener('change', (event) => {
  applyColorMode(event.matches);
});

const { app, router } = createRevitDowngradeApp();
// The prerendered page stays on screen until the route's view is loaded, so mounting never shows an empty page.
void router.isReady().then(() => {
  app.mount('#app');
});
