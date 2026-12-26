const test=require("node:test"), assert=require("node:assert/strict"),vm=require("node:vm"),fs=require("node:fs")
const source=fs.readFileSync(require("node:path").join(__dirname,"../site-extension/worker.js"),"utf8")
async function fixture(){
 let listener,ws;const badges=[]
 const tab={id:1,windowId:2,url:"https://example.org/",active:true,title:"Example",status:"complete"}
 const sent=[],updates=[]
 const chrome={runtime:{getURL:x=>x,onMessage:{addListener:f=>listener=f}},action:{setBadgeText(v){badges.push(v)}},windows:{get:async()=>({focused:true})},tabs:{get:async()=>({...tab}),update:async(id,{url})=>{updates.push(id);tab.url=url},onRemoved:{addListener(){},removeListener(){}}},scripting:{executeScript:async({func})=>[{documentId:"abc",result:String(func).includes("searchForm")?{active:true,url:tab.url}:tab.url}]}}
 class WebSocket{constructor(){ws=this;this.readyState=1}send(s){sent.push(JSON.parse(s))}addEventListener(){}}
 vm.runInNewContext(source,{chrome,WebSocket,URL,navigator:{userAgent:"Edg/"},setTimeout})
 listener({op:"pair",id:1,token:"a".repeat(64)},{url:"pair.html"},()=>{})
 await new Promise(r=>setImmediate(r))
 const run=m=>ws.onmessage({data:JSON.stringify(m)})
 await run({op:"ready"})
 await run({op:"inspect"})
 const request={op:"navigate",from:tab.url,url:tab.url+"search?q=test"}
 return {run,request,tab,sent,updates,badges,ws}
}
test("paired document navigates once and returns observed URL",async()=>{
 const f=await fixture()
 await f.run(f.request)
 assert.equal(f.sent.at(-1).url,f.request.url)
 await f.run(f.request)
 assert.deepEqual(f.updates,[1])
})
test("changed tab, source or destination blocks navigation",async()=>{
 for(const change of [f=>f.tab.active=false,f=>f.tab.url+="moved",f=>f.request.url="https://google.com/search?q=test"]){
 const f=await fixture()
 change(f)
 await f.run(f.request)
 assert.deepEqual(f.updates,[])
 }
})

test("same URL, inactive tab and badge cleanup", async()=>{
 const f=await fixture()
 await f.run({...f.request,url:f.tab.url})
 assert.equal(f.sent.at(-1).unchanged,true)
 assert.deepEqual(f.updates,[])
 f.tab.active=false
 await f.run({op:'inspect'})
 assert.equal(f.sent.at(-1).stage,'inspection')
 f.ws.onclose()
 assert.equal(f.badges.at(-1).tabId,f.tab.id)
 assert.equal(f.badges.at(-1).text,'')
})

test("invalid msg.op leaves active badge and socket intact", async()=>{
 let listener,ws,closed=false
 const badges=[]
 const tab={id:7,windowId:2,url:"https://example.org/",active:true,title:"Example",status:"complete"}
 const chrome={runtime:{getURL:x=>x,onMessage:{addListener:f=>listener=f}},action:{setBadgeText(v){badges.push(v)}},windows:{get:async()=>({focused:true})},tabs:{get:async()=>({...tab}),update:async()=>{},onRemoved:{addListener(){},removeListener(){}}},scripting:{executeScript:async()=>[{documentId:"abc",result:tab.url}]}}
 class WebSocket{constructor(){ws=this;this.readyState=1}send(){}close(){closed=true}addEventListener(){}}
 vm.runInNewContext(source,{chrome,WebSocket,URL,navigator:{userAgent:"Edg/"},setTimeout})
 listener({op:"pair",id:7,token:"a".repeat(64)},{url:"pair.html"},()=>{})
 await new Promise(r=>setImmediate(r))
 await ws.onmessage({data:JSON.stringify({op:"ready"})})
 assert.equal(badges.at(-1).text,"ON")
 const badgeCount=badges.length
 listener({op:"bogus",id:7,token:"b".repeat(64)},{url:"pair.html"},()=>{})
 listener({op:"pair",id:7,token:"short"},{url:"pair.html"},()=>{})
 assert.equal(closed,false)
 assert.equal(badges.length,badgeCount)
})
