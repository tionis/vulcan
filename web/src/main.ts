import { mount } from "svelte";
import App from "./App.svelte";
import { restoreFragment } from "./lib/api";
import "./app.css";

// Back from sign-in: the fragment the address had before it.
restoreFragment();
mount(App, { target: document.getElementById("app")! });
