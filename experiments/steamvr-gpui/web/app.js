const {invoke}=window.__TAURI__.core;
let state;
async function poll(){try{state=await invoke('status');document.getElementById('summary').textContent=state.gpui_thread?Math.round(state.fps)+' fps · '+state.frames+' frames · '+state.overlay:'GPUI起動待ち';document.getElementById('status').textContent=JSON.stringify(state,null,2);}catch(e){document.getElementById('summary').textContent=String(e);}}
async function clickControl(id){const r=state?.hitboxes[id];if(!r)return;const x=r[0]+r[2]/2,y=r[1]+r[3]/2;for(const kind of ['move','down','up'])await invoke('pointer',{event:{kind,x,y,delta:0}});}
for(const b of document.querySelectorAll('[data-control]'))b.onclick=()=>clickControl(b.dataset.control);
document.getElementById('snapshot').onclick=()=>invoke('snapshot');
document.getElementById('minimize').onclick=()=>invoke('minimize');
document.getElementById('stop').onclick=()=>invoke('stop_probe');
setInterval(poll,500);poll();

document.getElementById('reconnect').onclick=()=>invoke('reset_runtime');
