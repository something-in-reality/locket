import Locket.Spec

/-!
# Example histories

`shop` sells apples, and `mail` requests an email for each order. A history is a log: each transaction, followed by the
events that it publishes. An `Allowed` history is valid. In a `Refused` one, the last transaction is wrong: it publishes other
events than those after `instead`.
-/

namespace Locket.Examples

def set (key : Key) (value : String) : Event := ⟨key, some (.data value)⟩
def remove (key : Key) : Event := ⟨key, none⟩
/-- An app has handled the events of a type up to a position. -/
def handled (app type : String) (position : Nat) : Event := ⟨["handled", app, type], some (.position position)⟩
def deployed (configuration : Configuration) : Event := ⟨["configuration"], some (.configuration configuration)⟩

/-- The shop sells an apple to a visitor if there is one. The first version of `mail` fails without an address. -/
def code : String → Component
  | "shop", .request "deliver", _ => .ok [set ["stock", "apple"] "1"]
  | "shop", .request visitor, value =>
    if value ["stock", "apple"] = some (.data "1") then .ok [set ["order", visitor] "apple", set ["stock", "apple"] "0"]
    else .ok []
  | "mail 1", .event _ ⟨["order", "nobody"], _⟩, _ => .error "no address"
  | _, .event _ ⟨["order", visitor], _⟩, _ => .ok [set ["request", "mail", "resend", visitor] "thank you"]
  | _, _, _ => .ok []

def shop : String × App := ("shop", ⟨"shop", [], [["order"], ["stock"]]⟩)
def mail (component : String) : String × App := ("mail", ⟨component, [["order"]], [["request", "mail", "resend"]]⟩)

def one : Configuration := ⟨1, [("server", "system 1")], [shop, mail "mail 1"]⟩
def two : Configuration := ⟨2, [("server", "system 2")], [shop, mail "mail 2"]⟩
/-- `mail` is not declared yet. -/
def shopOnly : Configuration := { one with apps := [shop] }
/-- `shop` may not publish `stock`. -/
def restricted : Configuration := { one with apps := [("shop", ⟨"shop", [], [["order"]]⟩)] }

/-- The apps are deployed, and an apple is delivered. Every history below begins with this, unless it names another. -/
def opened : Log := [
  ⟨.deploy one, [deployed one, handled "mail" "order" 1]⟩,
  ⟨.call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩]

abbrev Allowed (log : Log) : Prop := Valid code log
abbrev Refused (before : Log) (last : Entry) (instead : List Event) : Prop :=
  ¬ Valid code (before ++ [last]) ∧ Valid code (before ++ [{ last with events := instead }])

/-! ## Allowed -/

/-- Alice buys the apple, and Bob finds none. An email is requested for Alice, and sent. -/
theorem sold : Allowed (opened ++ [
    ⟨.call "shop" (some "alice"), [set ["order", "alice"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨.call "shop" (some "bob"), []⟩,
    ⟨.call "mail" none, [handled "mail" "order" 4, set ["request", "mail", "resend", "alice"] "thank you"]⟩,
    ⟨.answer 7 "200", [set ["answer", "mail", "resend", "alice"] "200", remove ["request", "mail", "resend", "alice"]]⟩]) := by
  decide

/-- `mail` fails and stops at that order, while the shop continues. The next version begins with the order that failed. -/
theorem failed : Allowed (opened ++ [
    ⟨.call "shop" (some "nobody"), [set ["order", "nobody"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨.call "mail" none, [set ["failed", "mail", "order"] "no address"]⟩,
    ⟨.call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨.call "shop" (some "alice"), [set ["order", "alice"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨.deploy two, [deployed two, remove ["failed", "mail", "order"]]⟩,
    ⟨.call "mail" none, [handled "mail" "order" 4, set ["request", "mail", "resend", "nobody"] "thank you"]⟩,
    ⟨.call "mail" none, [handled "mail" "order" 8, set ["request", "mail", "resend", "alice"] "thank you"]⟩]) := by
  decide

/-- An app that is added begins with the events after its deployment: there is no email for Alice, who ordered before. -/
theorem added : Allowed [
    ⟨.deploy shopOnly, [deployed shopOnly]⟩,
    ⟨.call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨.call "shop" (some "alice"), [set ["order", "alice"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨.deploy two, [deployed two, handled "mail" "order" 5]⟩,
    ⟨.call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨.call "shop" (some "bob"), [set ["order", "bob"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨.call "mail" none, [handled "mail" "order" 8, set ["request", "mail", "resend", "bob"] "thank you"]⟩] := by
  decide

/-! ## Refused -/

/-- Alice and Bob both buy the last apple: Bob's call has read the stock before Alice's order. -/
theorem oversold : Refused (opened ++ [
    ⟨.call "shop" (some "alice"), [set ["order", "alice"] "apple", set ["stock", "apple"] "0"]⟩])
    ⟨.call "shop" (some "bob"), [set ["order", "bob"] "apple", set ["stock", "apple"] "0"]⟩
    (instead := []) := by
  decide

/-- An order is in the log without the change of the stock, a part of what the call publishes. -/
theorem partly : Refused opened
    ⟨.call "shop" (some "alice"), [set ["order", "alice"] "apple"]⟩
    (instead := [set ["order", "alice"] "apple", set ["stock", "apple"] "0"]) := by
  decide

/-- `mail` handles Bob's order, but not Alice's order before it. -/
theorem skipped : Refused (opened ++ [
    ⟨.call "shop" (some "alice"), [set ["order", "alice"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨.call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨.call "shop" (some "bob"), [set ["order", "bob"] "apple", set ["stock", "apple"] "0"]⟩])
    ⟨.call "mail" none, [handled "mail" "order" 7, set ["request", "mail", "resend", "bob"] "thank you"]⟩
    (instead := [handled "mail" "order" 4, set ["request", "mail", "resend", "alice"] "thank you"]) := by
  decide

/-- Two hosts have sent the same request, and both publish an answer. -/
theorem answered_twice : Refused (opened ++ [
    ⟨.call "shop" (some "alice"), [set ["order", "alice"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨.call "mail" none, [handled "mail" "order" 4, set ["request", "mail", "resend", "alice"] "thank you"]⟩,
    ⟨.answer 7 "200", [set ["answer", "mail", "resend", "alice"] "200", remove ["request", "mail", "resend", "alice"]]⟩])
    ⟨.answer 7 "200", [set ["answer", "mail", "resend", "alice"] "200", remove ["request", "mail", "resend", "alice"]]⟩
    (instead := []) := by
  decide

/-- A host that has not received the second configuration still runs the first version of `mail`, which fails. -/
theorem old_version : Refused (opened ++ [
    ⟨.call "shop" (some "nobody"), [set ["order", "nobody"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨.deploy two, [deployed two]⟩])
    ⟨.call "mail" none, [set ["failed", "mail", "order"] "no address"]⟩
    (instead := [handled "mail" "order" 4, set ["request", "mail", "resend", "nobody"] "thank you"]) := by
  decide

/-- Two people deploy at the same time, each a configuration with the number 2. -/
theorem same_number : Refused (opened ++ [⟨.deploy two, [deployed two]⟩])
    ⟨.deploy { two with apps := [shop] }, [deployed { two with apps := [shop] }, remove ["handled", "mail", "order"]]⟩
    (instead := []) := by
  decide

/-- The configuration does not permit the shop to publish `stock`. -/
theorem not_permitted : Refused [⟨.deploy restricted, [deployed restricted]⟩]
    ⟨.call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩
    (instead := []) := by
  decide

end Locket.Examples
