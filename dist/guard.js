function o(n,r){try{let e=`${new Date().toISOString()} ${n}: ${r}`;window.__TAURI_INTERNALS__?.invoke&&window.__TAURI_INTERNALS__.invoke("frontend_log",{message:e}).catch(()=>{}),console.error(e)}catch{}}window.addEventListener("error",n=>{o("error",`${n.message||n.error||"unknown"} @ ${n.filename||""}:${n.lineno||0}:${n.colno||0}
${n.error?.stack||""}`)});window.addEventListener("unhandledrejection",n=>{o("unhandledrejection",`${n.reason?.message||n.reason}
${n.reason?.stack||""}`)});
