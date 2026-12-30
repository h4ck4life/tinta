try{let e=localStorage.getItem("tinta-theme");e&&(document.documentElement.dataset.theme=e)}catch{}function o(e,t){try{let n=`${new Date().toISOString()} ${e}: ${t}`;window.__TAURI_INTERNALS__?.invoke&&window.__TAURI_INTERNALS__.invoke("frontend_log",{message:n}).catch(()=>{}),console.error(n)}catch{}}window.addEventListener("error",e=>{o("error",`${e.message||e.error||"unknown"} @ ${e.filename||""}:${e.lineno||0}:${e.colno||0}
${e.error?.stack||""}`)});window.addEventListener("unhandledrejection",e=>{o("unhandledrejection",`${e.reason?.message||e.reason}
${e.reason?.stack||""}`)});
