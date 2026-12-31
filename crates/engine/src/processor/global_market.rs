// mirror: @screeps/engine/src/processor/global-intents/market.js
// parity: FAITHFUL
//! Terminals and the market: sending between rooms, and the life of buy and sell orders.

use crate::atom;
use crate::common::calc_rooms_distance;
use crate::constants::{MARKET_TRANSACTIONS_KEPT, PWR_OPERATE_TERMINAL, TERMINAL_COOLDOWN};
use crate::doc::{Atom, Doc, DocRef, Obj, Val};
use crate::intents::UserIntents;
use crate::processor::global::{given, num, text, RoomEdits};
use crate::processor::market::{
    calc_market_fee, calc_transaction_cost, MARKET_FEE, MARKET_ORDER_LIFE_TIME_MS,
};
use crate::processor::rules;
use crate::world::World;
use std::collections::HashMap;

struct Terminal {
    room: String,
    seq: u64,
    obj: Obj,
    is_changed: bool,
}

impl Terminal {
    fn has_owner(&self) -> bool {
        !text(&self.obj, "user").is_empty()
    }

    fn stored(&self, resource: &str) -> f64 {
        self.obj.get("store").and_then(Val::as_obj).map_or(0.0, |s| num(s, resource))
    }

    fn add(&mut self, resource: &str, amount: f64) {
        let mut store = self.obj.get("store").and_then(Val::as_obj).cloned().unwrap_or_default();
        store.set(Atom::new(resource), Val::Num(num(&store, resource) + amount));
        self.set(atom!("store"), Val::Obj(store));
    }

    fn set(&mut self, key: Atom, value: Val) {
        self.obj.set(key, value);
        self.is_changed = true;
    }

    fn free_space(&self) -> f64 {
        let store = self.obj.get("store").and_then(Val::as_obj);
        let held: f64 = store.into_iter().flat_map(|s| &s.entries).filter_map(|(_, v)| v.as_f64()).sum();
        (num(&self.obj, "storeCapacity") - held).max(0.0)
    }

    /// What an operator's power leaves of the energy cost and the cooldown.
    fn ease(&self, tick: u64) -> f64 {
        let effects = self.obj.get("effects").and_then(Val::as_arr).into_iter().flatten();
        let mine = effects.filter_map(Val::as_obj).find(|e| num(e, "power") == PWR_OPERATE_TERMINAL as f64);
        mine.filter(|e| num(e, "endTime") > tick as f64)
            .and_then(|e| rules::power(PWR_OPERATE_TERMINAL, "effect", num(e, "level")))
            .unwrap_or(1.0)
    }

    fn rest(&mut self, tick: u64) {
        let cooldown = (TERMINAL_COOLDOWN.get() as f64 * self.ease(tick)).round();
        self.set(atom!("cooldownTime"), Val::Num(tick as f64 + cooldown));
    }
}

/// The terminals this tick needs, looked up by room when they are first asked for.
#[derive(Default)]
struct Terminals {
    by_room: HashMap<String, Option<Terminal>>,
}

impl Terminals {
    fn at(&mut self, world: &mut World, rooms: &mut RoomEdits, room: &str) -> Option<&mut Terminal> {
        if !self.by_room.contains_key(room) {
            let docs = rooms.docs(world, room);
            let found = docs.iter().rev().find(|d| text(&d.obj, "type") == "terminal");
            let found = found.map(|d| Terminal {
                room: room.to_string(),
                seq: d.seq,
                obj: d.obj.clone(),
                is_changed: false,
            });
            self.by_room.insert(room.to_string(), found);
        }
        self.by_room.get_mut(room)?.as_mut()
    }

    fn is_owned_by(&mut self, world: &mut World, rooms: &mut RoomEdits, room: &str, user: &str) -> bool {
        self.at(world, rooms, room).is_some_and(|t| text(&t.obj, "user") == user)
    }
}

struct Order {
    seq: u64,
    obj: Obj,
    /// The order as it was before this tick, unless it is new.
    before: Option<DocRef>,
    /// Its price changed this tick, so nobody can deal on it yet.
    is_repriced: bool,
    is_cancelled: bool,
}

impl Order {
    fn is_sell(&self) -> bool {
        text(&self.obj, "type") == "sell"
    }

    fn add(&mut self, key: Atom, change: f64) {
        let now = num(&self.obj, key.as_str());
        self.obj.set(key, Val::Num(now + change));
    }
}

struct Deal {
    user: String,
    order: usize,
    amount: f64,
    room: String,
}

pub fn process(world: &mut World, rooms: &mut RoomEdits, intents: &[(String, UserIntents)], tick: u64) {
    let mut terminals = Terminals::default();
    for (room, _) in std::mem::take(&mut world.index.terminal_sends) {
        send(world, rooms, &mut terminals, &room, tick);
    }
    const NAMES: [&str; 5] = ["createOrder", "changeOrderPrice", "extendOrder", "cancelOrder", "deal"];
    let is_asked = intents.iter().any(|(_, i)| NAMES.iter().any(|name| i.global.contains_key(*name)));
    if is_asked || world.market.orders.iter().any(|o| !text(&o.obj, "user").is_empty()) {
        run_market(world, rooms, &mut terminals, intents, tick);
    }
    for terminal in terminals.by_room.into_values().flatten().filter(|t| t.is_changed) {
        rooms.put(world, &terminal.room, Doc::new(terminal.seq, terminal.obj));
    }
}

fn send(world: &mut World, rooms: &mut RoomEdits, terminals: &mut Terminals, room: &str, tick: u64) {
    let Some(terminal) = terminals.at(world, rooms, room) else { return };
    let Some(order) = terminal.obj.get("send").and_then(Val::as_obj).cloned() else { return };
    terminal.set(atom!("send"), Val::Null);
    if num(&terminal.obj, "cooldownTime") > tick as f64 {
        return;
    }
    let to = text(&order, "targetRoomName");
    if !terminals.at(world, rooms, to).is_some_and(|t| t.has_owner()) {
        return;
    }
    let words = text(&order, "description");
    let note = if words.is_empty() {
        None
    } else {
        Some((atom!("description"), Val::str(words.replace('<', "&lt;"))))
    };
    let (resource, amount) = (text(&order, "resourceType"), num(&order, "amount"));
    if transfer(world, rooms, terminals, (room, to), room, resource, amount, note, tick) {
        if let Some(terminal) = terminals.at(world, rooms, room) {
            terminal.rest(tick);
        }
    }
}

/// Moves goods between two terminals; the one in room `payer` pays the energy.
#[allow(clippy::too_many_arguments)]
fn transfer(
    world: &mut World,
    rooms: &mut RoomEdits,
    terminals: &mut Terminals,
    (from, to): (&str, &str),
    payer: &str,
    resource: &str,
    amount: f64,
    note: Option<(Atom, Val)>,
    tick: u64,
) -> bool {
    let size = world.meta.width.max(world.meta.height) as i32;
    let Some(source) = terminals.at(world, rooms, from) else { return false };
    let (sender, has) = (text(&source.obj, "user").to_string(), source.stored(resource));
    if !sender.is_empty() && has < amount {
        return false;
    }
    let Some(target) = terminals.at(world, rooms, to) else { return false };
    let recipient = text(&target.obj, "user").to_string();
    let amount = if recipient.is_empty() { amount } else { amount.min(target.free_space()) };
    if amount.is_nan() || amount <= 0.0 {
        return false;
    }
    let range = calc_rooms_distance(from, to, size, true).unwrap_or(0);
    let Some(paying) = terminals.at(world, rooms, payer) else { return false };
    let mut cost = calc_transaction_cost(amount, range);
    if paying.ease(tick) != 1.0 {
        cost = (cost * paying.ease(tick)).ceil();
    }
    let needs = if payer == from && resource == "energy" { amount + cost } else { cost };
    if paying.stored("energy") < needs {
        return false;
    }
    // A trader without an owner has endless goods and room.
    for (room, owner, change) in [(to, &recipient, amount), (from, &sender, -amount)] {
        if !owner.is_empty() {
            terminals.at(world, rooms, room).into_iter().for_each(|t| t.add(resource, change));
        }
    }
    terminals.at(world, rooms, payer).into_iter().for_each(|t| t.add("energy", -cost));

    let mut record = Obj::new();
    record.set(atom!("_id"), Val::str(world.ids.next_id().as_str()));
    record.set(atom!("time"), Val::Num(tick as f64));
    for (key, user) in [(atom!("sender"), sender), (atom!("recipient"), recipient)] {
        if !user.is_empty() {
            record.set(key, Val::str(user.as_str()));
        }
    }
    record.set(atom!("resourceType"), Val::str(resource));
    record.set(atom!("amount"), Val::Num(amount));
    record.set(atom!("from"), Val::str(from));
    record.set(atom!("to"), Val::str(to));
    if let Some((key, value)) = note {
        record.set(key, value);
    }
    world.market.transactions.push(record);
    true
}

/// Changes a player's money, in thousandths of a credit, and writes it in their money history.
fn pay(world: &mut World, user: &str, change: f64, kind: &str, about: Obj, tick: u64) {
    let now = world.policy.vclock.now_ms();
    let Some(player) = world.users.get_mut(user) else { return };
    player.money += change;
    let mut record = Obj::new();
    record.set(atom!("date"), Val::Num(now as f64));
    record.set(atom!("tick"), Val::Num(tick as f64));
    record.set(atom!("type"), Val::str(kind));
    record.set(atom!("balance"), Val::Num(player.money / 1000.0));
    record.set(atom!("change"), Val::Num(change / 1000.0));
    record.set(atom!("market"), Val::Obj(about));
    let history = world.market.money_history.entry(user.to_string()).or_default();
    history.push(record);
    if history.len() > 2 * MARKET_TRANSACTIONS_KEPT {
        history.drain(..MARKET_TRANSACTIONS_KEPT);
    }
}

fn about_order(order: &Obj) -> Obj {
    let mut about = Obj::new();
    about.set(atom!("orderId"), Val::str(text(order, "_id")));
    about.set(atom!("type"), Val::str(text(order, "type")));
    about.set(atom!("resourceType"), Val::str(text(order, "resourceType")));
    about.set(atom!("price"), Val::Num(num(order, "price") / 1000.0));
    about.set(atom!("remainingAmount"), Val::Num(num(order, "remainingAmount")));
    about.set(atom!("roomName"), Val::str(text(order, "roomName")));
    about
}

/// Takes the fee for this order, or refuses when the player cannot pay it.
fn charge_fee(world: &mut World, user: &str, fee: f64, order: &Obj, tick: u64) -> bool {
    if world.users.get(user).is_none_or(|u| u.money < fee) {
        return false;
    }
    pay(world, user, -fee, "market.fee", about_order(order), tick);
    true
}

fn run_market(
    world: &mut World,
    rooms: &mut RoomEdits,
    terminals: &mut Terminals,
    intents: &[(String, UserIntents)],
    tick: u64,
) {
    let mut orders: Vec<Order> = std::mem::take(&mut world.market.orders)
        .iter()
        .map(|d| Order { seq: d.seq, obj: d.obj.clone(), before: Some(d.clone()), is_repriced: false, is_cancelled: false })
        .collect();
    let by_id: HashMap<String, usize> =
        orders.iter().enumerate().map(|(i, o)| (text(&o.obj, "_id").to_string(), i)).collect();
    let mut created = Vec::new();
    let mut deals = Vec::new();
    let mut direct_deals = Vec::new();

    for (user, given_by_user) in intents {
        for order in given(given_by_user, "createOrder") {
            created.extend(create_order(world, rooms, terminals, user, order, tick));
        }
        let own = |orders: &[Order], intent: &Obj| {
            by_id.get(text(intent, "orderId")).copied().filter(|i| text(&orders[*i].obj, "user") == user)
        };
        for intent in given(given_by_user, "changeOrderPrice") {
            let Some(i) = own(&orders, intent) else { continue };
            let (old, new) = (num(&orders[i].obj, "price"), num(intent, "newPrice"));
            if new.is_nan() || new <= 0.0 {
                continue;
            }
            orders[i].is_repriced |= new != old;
            let fee = calc_market_fee(new - old, num(&orders[i].obj, "remainingAmount"));
            if new > old && !charge_fee(world, user, fee, &orders[i].obj, tick) {
                continue;
            }
            orders[i].obj.set(atom!("price"), Val::Num(new));
        }
        for intent in given(given_by_user, "extendOrder") {
            let Some(i) = own(&orders, intent) else { continue };
            let more = num(intent, "addAmount");
            if more.is_nan() || more <= 0.0 {
                continue;
            }
            let fee = calc_market_fee(num(&orders[i].obj, "price"), more);
            if charge_fee(world, user, fee, &orders[i].obj, tick) {
                orders[i].add(atom!("remainingAmount"), more);
                orders[i].add(atom!("totalAmount"), more);
            }
        }
        for intent in given(given_by_user, "cancelOrder") {
            if let Some(i) = own(&orders, intent) {
                orders[i].obj.set(atom!("remainingAmount"), Val::Num(0.0));
                orders[i].is_cancelled = true;
            }
        }
        for intent in given(given_by_user, "deal") {
            let Some(&order) = by_id.get(text(intent, "orderId")) else { continue };
            let amount = num(intent, "amount");
            if orders[order].is_repriced || amount.is_nan() || amount <= 0.0 {
                continue;
            }
            let deal = Deal { user: user.clone(), order, amount, room: text(intent, "targetRoomName").to_string() };
            if rules::is_intershard(text(&orders[order].obj, "resourceType")) {
                direct_deals.push(deal);
            } else if terminals.is_owned_by(world, rooms, &deal.room, user) {
                deals.push(deal);
            }
        }
    }

    let size = world.meta.width.max(world.meta.height) as i32;
    let distance =
        |d: &Deal| calc_rooms_distance(&d.room, text(&orders[d.order].obj, "roomName"), size, true).unwrap_or(i32::MAX);
    deals.sort_by_key(distance);
    for deal in deals {
        settle(world, rooms, terminals, &mut orders[deal.order], &deal, tick);
    }
    for deal in direct_deals {
        settle_direct(world, &mut orders[deal.order], &deal, tick);
    }
    orders.retain_mut(|order| refresh(world, rooms, terminals, order, tick));
    // An order in which nothing changed stays the same one, so its text is not made and sent again.
    let install = |o: Order| match o.before {
        Some(before) if before.obj == o.obj => before,
        _ => Doc::new(o.seq, o.obj),
    };
    world.market.orders = orders.into_iter().chain(created).map(install).collect();
}

fn create_order(
    world: &mut World,
    rooms: &mut RoomEdits,
    terminals: &mut Terminals,
    user: &str,
    intent: &Obj,
    tick: u64,
) -> Option<Order> {
    let (price, total) = (num(intent, "price"), num(intent, "totalAmount"));
    let (resource, room) = (text(intent, "resourceType"), text(intent, "roomName"));
    let is_intershard = rules::is_intershard(resource);
    if !(price > 0.0 && total > 0.0)
        || !is_intershard && !rules::is_resource(resource)
        || !is_intershard && !terminals.is_owned_by(world, rooms, room, user)
    {
        return None;
    }
    let mut obj = Obj::new();
    obj.set(atom!("_id"), Val::str(world.ids.next_id().as_str()));
    obj.set(atom!("createdTimestamp"), Val::Num(world.policy.vclock.now_ms() as f64));
    obj.set(atom!("user"), Val::str(user));
    obj.set(atom!("active"), Val::Bool(false));
    obj.set(atom!("type"), Val::str(if text(intent, "type") == "sell" { "sell" } else { "buy" }));
    obj.set(atom!("amount"), Val::Num(0.0));
    obj.set(atom!("remainingAmount"), Val::Num(total));
    obj.set(atom!("resourceType"), Val::str(resource));
    obj.set(atom!("price"), Val::Num(price));
    obj.set(atom!("totalAmount"), Val::Num(total));
    if !room.is_empty() {
        obj.set(atom!("roomName"), Val::str(room));
    }
    if !is_intershard {
        obj.set(atom!("created"), Val::Num(tick as f64));
    }
    if !charge_fee(world, user, calc_market_fee(price, total), &obj, tick) {
        return None;
    }
    Some(Order { seq: world.ids.next_seq(), obj, before: None, is_repriced: false, is_cancelled: false })
}

fn settle(
    world: &mut World,
    rooms: &mut RoomEdits,
    terminals: &mut Terminals,
    order: &mut Order,
    deal: &Deal,
    tick: u64,
) -> Option<()> {
    let there = text(&order.obj, "roomName").to_string();
    let resource = text(&order.obj, "resourceType").to_string();
    let price = num(&order.obj, "price");
    if num(&terminals.at(world, rooms, &deal.room)?.obj, "cooldownTime") > tick as f64 {
        return None;
    }
    let (from, to) = if order.is_sell() { (&there, &deal.room) } else { (&deal.room, &there) };
    let mut amount = deal.amount.min(num(&order.obj, "remainingAmount"));
    let source = terminals.at(world, rooms, from)?;
    let seller = text(&source.obj, "user").to_string();
    if !seller.is_empty() {
        amount = amount.min(source.stored(&resource));
    }
    let target = terminals.at(world, rooms, to)?;
    let buyer = text(&target.obj, "user").to_string();
    if !buyer.is_empty() {
        amount = amount.min(target.free_space());
        let money = world.users.get(&buyer).map_or(0.0, |u| u.money);
        amount = ((amount * price).min(money) / price).floor();
    }
    if amount.is_nan() || amount <= 0.0 {
        return None;
    }
    let mut named = Obj::new();
    named.set(atom!("id"), Val::str(text(&order.obj, "_id")));
    named.set(atom!("type"), Val::str(text(&order.obj, "type")));
    named.set(atom!("price"), Val::Num(price / 1000.0));
    let note = Some((atom!("order"), Val::Obj(named)));
    if !transfer(world, rooms, terminals, (from, to), &deal.room, &resource, amount, note, tick) {
        return None;
    }
    let mut about = Obj::new();
    about.set(atom!("resourceType"), Val::str(resource.as_str()));
    about.set(atom!("roomName"), Val::str(there.as_str()));
    about.set(atom!("targetRoomName"), Val::str(deal.room.as_str()));
    about.set(atom!("price"), Val::Num(price / 1000.0));
    about.set(atom!("npc"), Val::Bool(seller.is_empty() || buyer.is_empty()));
    about.set(atom!("dealer"), Val::str(deal.user.as_str()));
    about.set(atom!("amount"), Val::Num(amount));
    if !seller.is_empty() {
        pay(world, &seller, amount * price, "market.sell", about.clone(), tick);
    }
    if !buyer.is_empty() {
        pay(world, &buyer, -amount * price, "market.buy", about, tick);
    }
    order.add(atom!("amount"), -amount);
    order.add(atom!("remainingAmount"), -amount);
    terminals.at(world, rooms, &deal.room)?.rest(tick);
    Some(())
}

/// Goods that belong to the player instead of a terminal, such as pixels, change hands at once.
fn settle_direct(world: &mut World, order: &mut Order, deal: &Deal, tick: u64) -> Option<()> {
    let maker = text(&order.obj, "user").to_string();
    let resource = text(&order.obj, "resourceType").to_string();
    let (buyer, seller) = if order.is_sell() { (&deal.user, &maker) } else { (&maker, &deal.user) };
    let has = *world.users.get(seller)?.resources.get(&resource).unwrap_or(&0.0);
    let amount = deal.amount.min(num(&order.obj, "amount")).min(num(&order.obj, "remainingAmount")).min(has);
    let cost = amount * num(&order.obj, "price");
    if amount <= 0.0 || world.users.get(buyer)?.money < cost {
        return None;
    }
    let mut about = Obj::new();
    about.set(atom!("resourceType"), Val::str(resource.as_str()));
    about.set(atom!("price"), Val::Num(num(&order.obj, "price") / 1000.0));
    about.set(atom!("amount"), Val::Num(amount));
    pay(world, seller, cost, "market.sell", about.clone(), tick);
    pay(world, buyer, -cost, "market.buy", about, tick);
    for (user, change) in [(seller, -amount), (buyer, amount)] {
        *world.users.get_mut(user)?.resources.entry(resource.clone()).or_insert(0.0) += change;
    }
    order.add(atom!("amount"), -amount);
    order.add(atom!("remainingAmount"), -amount);
    Some(())
}

/// Sets how much of the order can be dealt on now; returns whether the order stays.
fn refresh(
    world: &mut World,
    rooms: &mut RoomEdits,
    terminals: &mut Terminals,
    order: &mut Order,
    tick: u64,
) -> bool {
    let user = text(&order.obj, "user").to_string();
    if order.is_cancelled {
        return false;
    }
    if user.is_empty() {
        return true;
    }
    let (price, remaining) = (num(&order.obj, "price"), num(&order.obj, "remainingAmount"));
    let age = world.policy.vclock.now_ms() as f64 - num(&order.obj, "createdTimestamp");
    if age > MARKET_ORDER_LIFE_TIME_MS as f64 {
        let refund = remaining * price * MARKET_FEE;
        if refund > 0.0 {
            pay(world, &user, refund, "market.fee", about_order(&order.obj), tick);
        }
        return false;
    }
    let resource = text(&order.obj, "resourceType").to_string();
    let room = text(&order.obj, "roomName").to_string();
    let is_intershard = rules::is_intershard(&resource);
    let (money, own) = world
        .users
        .get(&user)
        .map_or((0.0, 0.0), |u| (u.money, *u.resources.get(&resource).unwrap_or(&0.0)));
    let terminal = terminals.at(world, rooms, &room);
    let is_owner = terminal.as_ref().is_some_and(|t| text(&t.obj, "user") == user);
    let mut amount;
    if order.is_sell() {
        let has = match &terminal {
            _ if is_intershard => own,
            Some(t) if is_owner => t.stored(&resource),
            _ => 0.0,
        };
        amount = has.min(remaining).max(0.0);
    } else {
        amount = (money / price).floor().min(remaining);
        if let Some(t) = terminal.filter(|t| t.has_owner()) {
            amount = amount.min(t.free_space());
        }
    }
    let is_active = amount > 0.0 && (order.is_sell() || is_intershard || is_owner);
    if order.is_sell() && !is_active && order.obj.get("active").and_then(Val::as_bool) != Some(true) {
        return true; // Stays as it was until there is something to sell.
    }
    order.obj.set(atom!("amount"), Val::Num(amount));
    order.obj.set(atom!("active"), Val::Bool(is_active));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mapgen::{generate_world, MapGenOptions};
    use crate::policy::{Compat, Policy};
    use crate::processor::global::process_global;
    use crate::world::UserState;

    fn ask(name: &str, fields: Vec<(Atom, Val)>) -> Vec<(String, UserIntents)> {
        let mut order = Obj::new();
        fields.into_iter().for_each(|(k, v)| order.set(k, v));
        let mut intents = UserIntents::new();
        intents.global.insert(name.into(), vec![order]);
        vec![("u1".into(), intents)]
    }

    #[test]
    fn an_order_costs_its_fee_and_can_be_cancelled() {
        let mut world = World::new(Policy::new(1, Compat::Private));
        let _ = generate_world(&mut world, &MapGenOptions::default()).unwrap();
        let mut u = UserState::new("u1".into(), "alice".into(), 20, world.policy.vclock.now_ms());
        u.money = 100_000.0;
        world.users.insert("u1".into(), u);
        let pixels = |room: &str| {
            vec![
                (atom!("type"), Val::str("buy")),
                (atom!("resourceType"), Val::str(if room.is_empty() { "pixel" } else { "energy" })),
                (atom!("price"), Val::Num(1000.0)),
                (atom!("totalAmount"), Val::Num(100.0)),
                (atom!("roomName"), Val::str(room)),
            ]
        };
        process_global(&mut world, &ask("createOrder", pixels("E0N0")), 1);
        assert!(world.market.orders.is_empty(), "a room without the player's terminal cannot trade");
        assert_eq!(world.users["u1"].money, 100_000.0);

        process_global(&mut world, &ask("createOrder", pixels("")), 1);
        assert_eq!(world.market.orders.len(), 1);
        assert_eq!(world.users["u1"].money, 95_000.0);
        process_global(&mut world, &[], 2);
        let before = world.market.orders.clone();
        process_global(&mut world, &[], 2);
        assert!(std::sync::Arc::ptr_eq(&before[0], &world.market.orders[0]), "nothing changed in it");
        world.users.get_mut("u1").unwrap().money = 3000.0;
        process_global(&mut world, &[], 2);
        assert_ne!(before[0].obj, world.market.orders[0].obj, "the player can pay for less now");
        let id = world.market.orders[0].id().unwrap().to_string();
        process_global(&mut world, &ask("cancelOrder", vec![(atom!("orderId"), Val::str(id.as_str()))]), 2);
        assert!(world.market.orders.is_empty());
    }
}
