// Development-only in-memory gateway. The production entry never imports it.
import { render } from "solid-js/web"
import { App } from "./app"
import { sample } from "./sample"

const { account, connect } = sample()
render(() => <App account={account} connect={connect} demo />, document.getElementById("chat")!)
