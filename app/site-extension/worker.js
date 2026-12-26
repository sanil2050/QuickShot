let current, generation=0, badgeTab
chrome.runtime.onMessage.addListener((msg,sender,reply)=>{
 if(sender.url!==chrome.runtime.getURL('pair.html')) return
 const isEnd=msg?.op==='end'
 const isPair=msg?.op==='pair'&&Number.isInteger(msg.id)&&/^[a-f0-9]{64}$/.test(msg.token)
 if(!isEnd&&!isPair)return
 const old=current, ticket=++generation
 if(badgeTab!=null){chrome.action.setBadgeText({text:'',tabId:badgeTab});badgeTab=null}
 old?.close()
 if(isEnd){reply('Disconnected');return}
 const closed=old&&old.readyState!==3?new Promise(resolve=>{old.addEventListener('close',resolve,{once:true});setTimeout(resolve,2400)}):Promise.resolve()
 const pair=()=>ticket===generation?start(msg,reply,ticket):reply('Pairing superseded')
 ;(old?closed.then(pair):pair()).catch(()=>reply('Open an HTTPS website in a normal tab.'))
 return true
})
async function start(msg,reply,ticket){
 const first=await chrome.tabs.get(msg.id)
 if(ticket!==generation)return reply("Pairing superseded")
 const origin=new URL(first.url).origin
 if(!first.active||first.incognito||!origin.startsWith('https://'))throw Error()
 const ws=current=new WebSocket("ws://127.0.0.1:47890/site")
 let prior=null, paired=false
 const send=data=>{if(ws===current&&ws.readyState===1)ws.send(JSON.stringify(data))}
 ws.onopen=()=>{send({type:'auth',token:msg.token});msg.token=null}
 ws.onclose=()=>{if(!paired)reply('Pairing failed. Disconnect any other paired tab.');if(current===ws){current=null;chrome.action.setBadgeText({text:'',tabId:first.id})}}
 async function active(){
 const t=await chrome.tabs.get(first.id)
 if(current!==ws||!t.active||t.windowId!==first.windowId||!(await chrome.windows.get(t.windowId)).focused||new URL(t.url).origin!==origin||t.incognito||t.pendingUrl)throw Error()
 return t
 }
 const close=id=>{if(id===first.id)ws.close()}
 chrome.tabs.onRemoved.addListener(close)
 ws.addEventListener('close',()=>chrome.tabs.onRemoved.removeListener(close))
 ws.onmessage=async e=>{
 let op
 try{
 const m=JSON.parse(e.data);op=m.op
 if(m.op==='ready'){if(current!==ws||ticket!==generation)return;badgeTab=first.id;paired=true;chrome.action.setBadgeText({text:'ON',tabId:first.id});reply('Paired. Keep this tab focused.');return}
 if(m.op==='ping'){send({pong:true});return}
 if(m.op==='inspect'){
 const t=await active()
 const [doc]=await chrome.scripting.executeScript({target:{tabId:t.id},func:()=>{
 function searchForm(){
 const candidates=[...document.querySelectorAll('input[type=search],input[role=searchbox], [role=search] input,header input[placeholder*="search" i],nav input[placeholder*="search" i]')].filter(e=>e.form && e.name && e.getClientRects().length && !e.disabled && !e.readOnly && ['search','text'].includes(e.type))
 if(candidates.length!==1)return null
 const el=candidates[0], f=el.form, u=new URL(f.action)
 if(f.method!=='get'||u.origin!==location.origin||f.target&&f.target!=='_self'||[...f.elements].some(e=>e.type==='password'||/cc-|one-time-code/.test(e.autocomplete)))return null
 return {key:el.name,action:u.href}
}
 return {form:searchForm(),url:location.href,active:document.hasFocus()&&!document.hidden}
 }})
 if(!doc?.result?.active||doc.result.url!==t.url||!doc.documentId)throw Error()
 prior={url:t.url,doc:doc.documentId,at:Date.now()}
 send({title:t.title,url:t.url,form:doc.result.form,process:navigator.userAgent.includes('Edg/')?'msedge.exe':'chrome.exe'})
 return
 }
 if(m.op==='navigate'){
 const saved=prior;prior=null
 if(!saved||Date.now()-saved.at>1500||m.from!==saved.url||new URL(m.url).origin!==origin)throw Error()
 const t=await active()
 if(t.url!==m.from)throw Error()
 const [doc]=await chrome.scripting.executeScript({target:{tabId:t.id,documentIds:[saved.doc]},func:()=>document.hasFocus()&&!document.hidden&&location.href})
 if(doc?.result!==m.from||(await active()).url!==m.from||ws.readyState!==1)throw Error()
 if(m.url===m.from && t.status==='complete'){send({url:t.url,unchanged:true});return}
 await chrome.tabs.update(t.id,{url:m.url})
 for(let i=0;i<32;i++){
 await new Promise(r=>setTimeout(r,140))
 const tab=await chrome.tabs.get(t.id)
 if(!tab.active)throw Error()
 if(tab.status==='complete'&&!tab.pendingUrl&&tab.url!==m.from){
 const live=await active()
 const [d]=await chrome.scripting.executeScript({target:{tabId:t.id},func:()=>document.hasFocus()&&!document.hidden&&document.readyState!=='loading'&&location.href})
 if(d?.result===live.url){send({url:live.url});return}
 }
 }
 throw Error()
 }
 }catch{prior=null;send({error:'Tab not confirmed',stage:op==='inspect'?'inspection':'uncertain'})}
 }
}
