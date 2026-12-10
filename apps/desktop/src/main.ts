import { mount } from 'svelte';
import App from './App.svelte';
import './workspace.css';

const target = document.querySelector('#app');
if (!target) throw new Error('OpenNAS root element missing');
mount(App, { target });
