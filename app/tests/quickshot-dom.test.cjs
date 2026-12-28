// Run with node --test against a path supplied via QUICKSHOT_APP.
const test = require("node:test")
const assert = require("node:assert/strict")
const fs = require("node:fs")
const vm = require("node:vm")
const source = fs.readFileSync(require('node:path').join(process.env.QUICKSHOT_APP || require('node:path').resolve(__dirname,'..'), "src", "cdp.rs"),"utf8")
const script = name => source.split("const "+name)[1].split('r#"')[1].split('"#;')[0]
const inspect = script("INSPECT_DOM_JS")
const act = script("ACTION_JS")

function fixture(tagName="INPUT",type="text") {
    const state = {focused:true,hidden:false,clicks:0,events:0}
    const attrs = {type}
    const el = {tagName,type,value:"",isConnected:true,getAttribute:k=>attrs[k],id:"",
        getBoundingClientRect:()=>({width:80,height:25,left:10,top:10}),
        closest:()=>null, matches:sel=>sel===':disabled'&&!!el.disabled, contains:v=>v===el, querySelector:()=>null,
        click(){state.clicks++;this.checked=!this.checked},
        focus(){doc.activeElement=this},
        dispatchEvent(){state.events++}}
    const doc = {hasFocus:()=>state.focused,visibilityState:"visible",title:"Dummy",
        querySelectorAll:()=>[el],elementFromPoint:()=>state.hidden?null:el}
    const env=vm.createContext({document:doc,location:{href:"https://example.invalid/",protocol:"https:",origin:"https://example.invalid"},
        getComputedStyle:()=>({visibility:"visible",opacity:"1"}),innerHeight:400,innerWidth:700,devicePixelRatio:1,Event:class{}})
    return {state,el,attrs,env,inspect:()=>vm.runInContext(inspect,env),
        act:(phase,kind="type",submit=false)=>vm.runInContext(act+"("+JSON.stringify({phase,kind,id:1,value:"fixture",submit})+")",env)}
}
test("no private fields, no field values, no data attributes",()=>{
    for(const type of ["password","text","search"]){
        const f=fixture("INPUT",type)
        f.el.value="SYNTHETIC_MARKER"
        const data=f.inspect()
        assert(!JSON.stringify(data).includes("SYNTHETIC_MARKER"))
        assert.equal(data.items.length,type==="password"?0:1)
        assert(!f.act("check"))
    }
    const f=fixture()
    f.attrs.autocomplete="section-checkout cc-number"
    assert.equal(f.inspect().items.length,0)
})
test("tab changes, detached, obscured, relabeled or protected elements receive no input",()=>{
    for(const change of [f=>f.state.focused=false,f=>f.env.location.href+="changed",f=>f.el.isConnected=false,
        f=>f.state.hidden=true,f=>f.attrs["aria-label"]="Changed",f=>f.attrs.type="password",f=>f.el.readOnly=true]){
        const f=fixture()
        f.inspect()
        assert(f.act("check"))
        change(f)
        assert(!f.act("act"))
        assert.equal(f.state.events,0)
    }
})
test("the postcheck reads live text, including a reverted value",()=>{
    const f=fixture()
    f.inspect()
    assert(f.act("act"))
    assert(f.act("after"))
    f.el.value=""
    assert(!f.act("after"))
})
test("checkbox state is evidence, a missing node is not",()=>{
    const f=fixture("INPUT","checkbox")
    f.attrs["aria-label"]="Sort"
    f.el.checked=false
    f.inspect()
    assert(f.act("check","click"))
    assert(f.act("act","click"))
    assert(f.act("after","click"))
    f.el.isConnected=false
    assert(!f.act("after","click"))
})

test("submit checks all associated controls and rechecks after input events",()=>{
    for(const ac of ["one-time-code","section-foo cc-number","cc-exp-month","cc-csc",""]){
        const f=fixture()
        let submitted=0
        f.el.form={action:"https://example.invalid/send",elements:[f.el,{getAttribute:k=>k==="autocomplete"?ac:""}],requestSubmit(){submitted++}}
        f.inspect()
        assert.equal(f.act("check","type",true),!ac)
        if(!ac) {
            f.el.dispatchEvent=()=>f.el.form.elements.push({getAttribute:()=>"one-time-code"})
            assert.equal(f.act("act","type",true),false)
            assert.equal(submitted,0)
        }
    }
})
test("default form buttons cannot silently submit",()=>{
    const f=fixture("BUTTON","submit")
    f.attrs["aria-label"]="Next"
    f.el.form={action:"https://example.invalid/"}
    f.inspect()
    assert.equal(f.act("check","click"),false)
    assert.equal(f.state.clicks,0)
})

test("structural comparison tolerates ±3px jitter but rejects >10px drift or disabled/label changes",()=>{
    // ±3px jitter passes
    const f=fixture()
    let rect={width:80,height:25,left:10,top:10}
    f.el.getBoundingClientRect=()=>rect
    f.inspect()
    assert.equal(f.act("check"),true)
    rect={width:83,height:28,left:13,top:7}
    assert.equal(f.act("act"),true)
    assert.equal(f.state.events,2)

    // >10px drift fails
    const fDrift=fixture()
    let rectDrift={width:80,height:25,left:10,top:10}
    fDrift.el.getBoundingClientRect=()=>rectDrift
    fDrift.inspect()
    assert.equal(fDrift.act("check"),true)
    rectDrift={width:80,height:25,left:25,top:10}
    assert.equal(fDrift.act("act"),false)
    assert.equal(fDrift.state.events,0)

    // disabled change fails
    const fDis=fixture()
    fDis.inspect()
    assert.equal(fDis.act("check"),true)
    fDis.el.disabled=true
    assert.equal(fDis.act("act"),false)
    assert.equal(fDis.state.events,0)
})
test("ARIA click needs an observed change and refuses a stale toggle",()=>{
    for(const name of ["aria-current","aria-checked","aria-expanded"]){
        const f=fixture("BUTTON","button")
        f.attrs["aria-label"]="Notifications"
        f.attrs[name]="false"
        f.el.click=()=>{}
        f.inspect()
        assert(f.act("act","click"))
        assert(!f.act("after","click"))
        f.attrs[name]="true"
        assert(f.act("after","click"))
        assert(!f.act("act","click"))
    }
})
test("bounded scroll waits for lazy loads, stops at a stable end, rejects lost focus",()=>{
    const f=fixture()
    const el={scrollHeight:1800,clientHeight:500,scrollTop:0,scrollBy({top}){this.scrollTop=Math.min(this.scrollTop+top,this.scrollHeight-this.clientHeight)}}
    f.env.document.scrollingElement=el
    const step=(start=false)=>vm.runInContext(script("END_SCROLL_JS")+"("+start+",true)",f.env)
    assert.equal(step(true),"step")
    assert.equal(el.scrollTop,70)
    el.scrollTop=1300
    assert.equal(step(),"wait")
    el.scrollHeight=2000
    assert.equal(step(),"step")
    el.scrollTop=1500
    for(let i=0;i<5;i++)assert.equal(step(),"wait")
    assert.equal(step(),"end")
    f.state.focused=false
    assert.equal(step(),null)
    f.state.focused=true
    f.env.location.href+="other"
    assert.equal(step(),null)
})

test("only the inspected HTTPS link can supply destination evidence",()=>{
    const f=fixture("A","")
    f.attrs["aria-label"]="Connections"
    f.el.href="https://example.invalid/connections/"
    f.inspect()
    assert.equal(f.act("href","click"),f.el.href)
    f.el.href+="changed"
    assert(!f.act("href","click"))
    f.el.href=f.env.location.href
    f.inspect()
    assert(!f.act("href","click"))
})

test("an explicitly controlled panel opening verifies a plain button without repeating input",()=>{
    for(const mode of ["open","delayed","unrelated","duplicate","replaced","retarget","covered","tab"]){
        const f=fixture("BUTTON","button")
        f.attrs["aria-label"]="Details"
        f.attrs["aria-controls"]="panel"
        const doc=f.env.document
        let node={...f.el,ownerDocument:doc,hidden:true,contains:()=>false}
        doc.querySelectorAll=selector=>selector==='[id="panel"]'?(mode==="duplicate"?[node,node]:[node]):[f.el]
        f.el.click=()=>{
            f.state.clicks++
            if(mode==="replaced")node={...node}
            if(mode==="retarget")f.attrs["aria-controls"]="other"
            if(mode==="covered")f.state.hidden=true
            if(mode==="tab")f.state.focused=false
            if(!["delayed","unrelated"].includes(mode))node.hidden=false
        }
        f.inspect()
        assert(f.act("check","click"))
        assert(f.act("act","click"))
        assert.equal(f.act("after","click"),["open","covered"].includes(mode),mode)
        if(mode==="delayed"){
            node.hidden=false
            assert(f.act("after","click"))
        }
        assert.equal(f.state.clicks,1)
    }
})
test("a changed panel binding before click gets no input",()=>{
    const f=fixture("BUTTON","button")
    f.attrs["aria-label"]="Details"
    f.attrs["aria-controls"]="one"
    f.inspect()
    f.attrs["aria-controls"]="two"
    assert(!f.act("act","click"))
    assert.equal(f.state.clicks,0)
})
