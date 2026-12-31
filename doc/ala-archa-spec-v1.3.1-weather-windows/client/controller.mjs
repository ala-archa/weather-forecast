import {summarize} from './summary.mjs'

// Instantiate once per view. All times here are in ms. A null return means
// "ignore this callback", never "clear the newer generation".
export function createDisplayGate(monotonicMs) {
  let current = null

  // Start BEFORE requesting /status. Even a slow status response consumes time.
  function begin() {
    current = Object.freeze({started:monotonicMs()})
    return current
  }

  function close(ticket, state='offline') {
    if (current===null || ticket!==current) return null
    current = null
    return {state,cards:[]}
  }

  // Recheck at the last synchronous step before drawing and on the timer.
  // Validate v1, the environment, selected coordinates and stream upstream.
  function display(ticket, data) {
    if (current===null || ticket!==current) return null
    const result = summarize(data)
    if (!result.cards.length)
      return result.state==='invalid_plan' ? result : close(ticket,result.state)
    const now = monotonicMs()
    const elapsed = now-ticket.started
    const hour = 3600000
    const intoHour = Date.parse(data.status.now) - Date.parse(data.manifest.anchor)
      - result.first*hour
    const remaining = hour-intoHour
    if (!Number.isFinite(elapsed) || elapsed<0 || !(remaining>0 && remaining<=hour))
      return close(ticket,'reload')
    if (elapsed>=remaining) return close(ticket,'reload')
    return {...result,recheckAt:ticket.started+remaining}
  }

  return {begin,display,close}
}
