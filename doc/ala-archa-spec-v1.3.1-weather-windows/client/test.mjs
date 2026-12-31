import assert from 'node:assert/strict'
import {readFileSync} from 'node:fs'
import {summarize} from './summary.mjs'
import {createDisplayGate} from './controller.mjs'

const raw = readFileSync(new URL('./fixture.json', import.meta.url),'utf8')
function sample(changes={}) {
  const f=JSON.parse(raw)
  Object.assign(f.plan,changes)
  return f
}
const f=sample(), original=JSON.stringify(f)
const result=summarize(f), [a,b,c]=result.cards
assert.equal(JSON.stringify(f),original)
assert.equal(result.state,'stale')
assert.equal(result.kind,'synthetic')
assert.equal(result.z_m,3369)
assert.equal(a.main.start,'2026-01-02T00:00:00Z')
assert.equal(a.main.end,'2026-01-02T12:00:00Z')
assert.equal(a.stages[0].end,a.stages[1].start)
assert.equal(a.stages[1].end,a.reserve.start)
assert.equal(a.main.temperatureMin.value,-3.4)
assert.equal(a.main.gustMax.value,8.6)
assert(Math.abs(a.main.windMax.value-Math.hypot(3.6,-3.3))<1e-12)
assert.deepEqual(a.main.precipBlocks.map(q=>q.mm),[0,0])
assert.deepEqual(b.main.precipBlocks.map(q=>q.mm),[8.03,1.18])
assert.equal(c.main.end,'2026-01-04T12:00:00Z')
assert.equal(c.reserve.state,'outside')
assert.equal(c.main.gustMax.value,13.2)
assert.equal(summarize(sample({hour:7})).cards[2].main.state,'outside')

const first=sample({date:'2026-01-01',hour:18,length:1,split:null,reserve:0,days:1})
const one=summarize(first).cards
assert.equal(one.length,1)
assert.equal(one[0].currentHour,true)
assert.equal(one[0].main.hours,1)
assert.equal(one[0].reserve,null)
assert.equal(one[0].stages.length,0)
assert.equal(summarize(sample({date:'2026-01-01',hour:17})).cards[0].main.state,'outside')
const x=sample({date:'2026-01-01',hour:23,length:11,split:1,reserve:3})
const midnight=summarize(x).cards[0]
assert.equal(midnight.stages[0].end,'2026-01-01T18:00:00Z')
assert.deepEqual(midnight.main.precipBlocks.map(b=>b.hours),[6,3,1,1])
assert.equal(midnight.reserve.hours,3)
assert.deepEqual(summarize(sample({length:24})).cards[0].main.precipBlocks.map(b=>b.hours),[24])

// Null must never become zero. Keep unrelated fields, other blocks and stages.
const missing=sample()
Object.assign(missing.point.series[12],{precip:null,t2:null,p_gust:null,flags:64|8|16})
Object.assign(missing.point.series[24],{gust:55,t2:-77})
const card=summarize(missing).cards[0]
assert.deepEqual(card.main.temperatureMin,{count:11,value:null})
assert.equal(card.main.precipBlocks[0].mm,null)
assert.equal(card.main.precipBlocks[1].mm,0)
assert.equal(card.main.precipBlocks[0].disaggregated,true)
assert.equal(card.stages[1].temperatureMin.count,6)
assert.equal(card.main.proxy,true)
assert.equal(card.main.gustMax.value,8.6)
assert.equal(card.reserve.gustMax.value,55)
assert.equal(card.reserve.temperatureMin.value,-77)
assert(!('p_gust' in card.main) && !('p_wet' in card.main) && !('score' in card))
const masked=sample()
masked.point.z_m=null
assert.deepEqual(summarize(masked),{state:'no_dem',cards:[]})
for (const p of [{length:0},{length:25},{hour:24},{hour:0.5},{days:4},{days:0},
  {split:0},{split:12},{date:'2026-02-29'},{reserve:4},{row:167},{col:-1},{hour:'6'}])
  assert.deepEqual(summarize(sample(p)),{state:'invalid_plan',cards:[]})

for (const state of ['expired','empty','clock_unknown'])
  assert.deepEqual(summarize({status:{state},plan:f.plan}),{state,cards:[]})
const age13=sample()
age13.status.now='2026-01-01T13:00:00Z'
assert.equal(summarize(age13).state,'reload')
Object.assign(age13.status,{first_offset:13,usable_hours:71})
age13.point.series.shift()
assert.equal(summarize(age13).usable,71)
assert.equal(summarize(age13).cards[2].main.state,'covered')
for (const change of [
  o=>o.point.seq++, o=>o.manifest.seq++, o=>o.status.stream='other', o=>o.point.row++,
  o=>o.point.series[1].start=o.point.series[0].start, o=>o.point.series.pop(),
  o=>o.point.series[0].gust=-32768, o=>o.point.series[0].flags=null,
  o=>o.point.series[0].t2=NaN, o=>o.manifest.kind='operational',
  o=>o.status.now='2026-01-04T12:00:00Z'
]) {
  const bad=sample()
  change(bad)
  assert.deepEqual(summarize(bad),{state:'reload',cards:[]})
}
// J06: validate the last requested civil date as well as the first.
for (const [date,days] of [['9999-12-31',3],['9999-12-30',3],['0000-01-01',1]])
  assert.deepEqual(summarize(sample({date,days})),{state:'invalid_plan',cards:[]})
assert.deepEqual(summarize(sample({date:'9999-12-29'})).cards.map(c=>c.date),
  ['9999-12-29','9999-12-30','9999-12-31'])
assert.deepEqual(summarize(sample({date:'2028-02-28'})).cards.map(c=>c.date),
  ['2028-02-28','2028-02-29','2028-03-01'])

// J07: invalid data is local to one field and to the segments which contain it.
const damaged=sample()
Object.assign(damaged.point.series[12],{gust:0,precip:1e307})
const before=JSON.stringify(damaged)
const damagedCard=summarize(damaged).cards[0]
assert.equal(before,JSON.stringify(damaged))
assert.deepEqual(damagedCard.main.invalid,['gust','precip'])
assert.equal(damagedCard.main.windMax.value,a.main.windMax.value)
assert.deepEqual(damagedCard.main.gustMax,{count:11,value:null})
assert.deepEqual(damagedCard.main.precipBlocks.map(b=>[b.mm,b.invalid]),[[null,true],[0,false]])
assert.deepEqual(damagedCard.stages[1],a.stages[1])
assert.deepEqual(damagedCard.reserve,a.reserve)
assert.equal(card.main.precipBlocks[0].invalid,false) // plain null
assert.deepEqual(card.main.invalid,[])
function firstHour(change) {
  const data=sample(first.plan)
  Object.assign(data.point.series[0],change)
  return summarize(data).cards[0].main
}
for (const mm of [-0.01,0.001,327.68,1e307]) {
  const block=firstHour({precip:mm}).precipBlocks[0]
  assert.equal(block.mm,null)
  assert.equal(block.invalid,true)
}
for (const mm of [0,0.01,0.29,327.67])
  assert.equal(firstHour({precip:mm}).precipBlocks[0].mm,mm)
const heavy=sample({length:24})
for (const r of heavy.point.series) r.precip=327.67
assert.equal(summarize(heavy).cards[0].main.precipBlocks[0].mm,7864.08)
assert.equal(firstHour({gust:4.1,wind_speed:4.2}).gustMax.value,4.1)
assert.equal(firstHour({gust:4.1,wind_speed:4.20001}).gustMax.value,null)
assert.equal(firstHour({gust:4.1,wind_speed:null}).gustMax.value,4.1)
assert.equal(firstHour({gust:null,wind_speed:4.2}).windMax.value,4.2)
assert.equal(firstHour({gust:3276.8,wind_speed:4.2}).gustMax.value,null)

// J08 / J19 (client): no actual wall clock, network, inactive or hidden hours.
const last=sample({date:'2026-01-04',hour:17,length:1,split:null,reserve:0,days:1})
Object.assign(last.status,{now:'2026-01-04T11:59:59Z',first_offset:83,usable_hours:1})
last.point.series=last.point.series.slice(-1)
let mono=3000
const gate=createDisplayGate(()=>mono)
const ticket=gate.begin()
mono+=999
assert.equal(gate.display(ticket,last).cards[0].main.state,'covered')
assert.equal(gate.display(ticket,last).recheckAt,4000)
mono+=1
assert.deepEqual(gate.display(ticket,last),{state:'reload',cards:[]})
assert.equal(gate.display(ticket,last),null)
const slow=gate.begin()
mono+=1100
assert.deepEqual(gate.display(slow,last),{state:'reload',cards:[]})
const offline=gate.begin()
assert.deepEqual(gate.close(offline),{state:'offline',cards:[]})
mono+=1100
assert.equal(gate.display(offline,last),null)
const current=gate.begin()
const changed=gate.begin() // same clock tick, different generation
assert.equal(gate.display(current,f),null)
assert.equal(gate.close(current),null)
const newer=sample()
newer.status.seq=newer.point.seq=newer.manifest.seq=2
assert.equal(gate.display(changed,newer).seq,2)
mono+=1800000 // even a non-final hour requires revalidation
assert.deepEqual(gate.display(changed,newer),{state:'reload',cards:[]})
const invalidClock=gate.begin()
mono--
assert.deepEqual(gate.display(invalidClock,f),{state:'reload',cards:[]})
console.log('OK: /map/v1, dates, stages, reserve, gaps, flags, units, 83:59:59, offline, seq')
