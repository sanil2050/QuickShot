const $=s=>document.querySelector(s)
async function request(op,token){
 const [t]=await chrome.tabs.query({currentWindow:true,active:true})
 $('#status').textContent=await chrome.runtime.sendMessage({op,token,id:t.id})
}
$('#pair').onclick=()=>{
 const m=$('input').value.match(/const quickShotToken="([a-f0-9]{64})";/)
 $('input').value=''
 if(!m){$('#status').textContent='Copy a fresh snippet from QuickShot.';return}
 request('pair',m[1])
}
$('#end').onclick=()=>request('end')
$('#scan').onclick=async()=>{
 const [t]=await chrome.tabs.query({currentWindow:true,active:true})
 if(!t.url?.startsWith('https://'))return
 const run=async (func,args=[])=> (await chrome.scripting.executeScript({target:{tabId:t.id},func,args}))[0].result
 const list=await run(()=>{
 const items=[...document.querySelectorAll('select')].filter(e=>!e.disabled&&!e.multiple&&e.getClientRects().length&&/filter|sort|price|min|max/i.test([e.id,e.name,e.ariaLabel,e.labels?.[0]?.innerText].join(' '))&&!/cc-|card|pass|payment|otp/i.test([e.name,e.autocomplete,e.id].join(' ')))
 globalThis.qsFilters=items.map(e=>({e,opts:[...e.options],url:location.href}))
 return items.map(e=>({name:e.ariaLabel||e.labels?.[0]?.innerText||e.name||e.id,options:[...e.options].map(o=>o.textContent),index:e.selectedIndex}))
 })
 $('#controls').replaceChildren()
 list.forEach((f,i)=>{
 const pick=document.createElement('select'),apply=document.createElement('button')
 f.options.forEach(s=>pick.add(new Option(s)))
 pick.selectedIndex=f.index;apply.textContent='Apply '+f.name
 apply.onclick=async()=>{
 const [active]=await chrome.tabs.query({active:true,currentWindow:true})
 if(active.id!==t.id||active.url!==t.url)return
 try{$('#status').textContent=await run(async(i,j,text)=>{
 const a=globalThis.qsFilters?.[i],e=a?.e
 if(!e?.isConnected||document.hidden||a.url!==location.href||e.disabled||!e.getClientRects().length||!a.opts[j]||a.opts[j].disabled||e.options[j]!==a.opts[j]||a.opts[j].textContent!==text)return 'Inspect again'
 const r=e.getBoundingClientRect()
 if(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2)!==e)return 'Filter covered'
 e.selectedIndex=j
 for(const name of ['input','change'])e.dispatchEvent(new Event(name,{bubbles:true}))
 await new Promise(r=>setTimeout(r,300))
 return e.isConnected&&e.selectedIndex===j&&e.options[j]===a.opts[j]?'Selection confirmed. Check results.':'Selection unverified.'
 },[i,pick.selectedIndex,pick.options[pick.selectedIndex].text])}catch{$('#status').textContent='Check page after navigation.'}
 }
 $('#controls').append(pick,apply)
 })
 if(!list.length)$('#status').textContent='No visible native filter selects.'
}