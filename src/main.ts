import { createApp } from 'vue';
import { createPinia } from 'pinia';
import App from './App.vue';
import './styles/fluent-win11.css';

window.addEventListener('contextmenu', (e) => {
  const target = e.target;
  if (
    target instanceof HTMLElement &&
    (target.tagName === 'INPUT' || target.tagName === 'TEXTAREA' || target.isContentEditable)
  ) {
    return;
  }
  e.preventDefault();
});

const app = createApp(App);
app.use(createPinia());
app.mount('#app');
