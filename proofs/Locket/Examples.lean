import Locket.Spec

/-!
# Example histories

`shop` sells apples, and `mail` requests an email for each order. A history contains the position of each
transaction, the transaction and the events that it publishes. An `Allowed` history is valid. In a `Refused` one, the last
transaction is wrong: it publishes other events than those after `instead`.
-/

namespace Locket.Examples

def set (key : Key) (value : String) : Event := ⟨key, some (.data value)⟩
def remove (key : Key) : Event := ⟨key, none⟩
/-- An app has handled the events of a type up to a position. -/
def handled (app type : String) (position : Nat) : Event := ⟨["handled", app, type], some (.position position)⟩
/-- An app begins with the later events of a type. -/
def start (app type : String) : Event := ⟨["handled", app, type], some .start⟩
def deployed (configuration : Configuration) : Event := ⟨["configuration"], some (.configuration configuration)⟩

/-- A request to the shop is the number of an order. The shop accepts it if there is an apple, and fails at the request `panic`.
The first version of `mail` fails at the order 13 while the stock is empty. -/
def code : String → Component
  | "shop", .request "deliver", _ => .ok [set ["stock", "apple"] "1"]
  | "shop", .request "panic", _ => .error "panicked"
  | "shop", .request order, value =>
    if value ["stock", "apple"] = some (.data "1") then .ok [set ["order", order] "apple", set ["stock", "apple"] "0"]
    else .ok []
  | "mail 1", .event _ ⟨["order", "13"], _⟩, value =>
    if value ["stock", "apple"] = some (.data "0") then .error "no stock"
    else .ok [set ["request", "mail", "resend", "13"] "thank you"]
  | _, .event _ ⟨["order", order], _⟩, _ => .ok [set ["request", "mail", "resend", order] "thank you"]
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
def opened : History := [
  ⟨1, .deploy one, [deployed one, start "mail" "order"]⟩,
  ⟨3, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩]

abbrev Allowed (history : History) : Prop := Valid code history
abbrev Refused (before : History) (last : Entry) (instead : List Event) : Prop :=
  ¬ Valid code (before ++ [last]) ∧ Valid code (before ++ [{ last with events := instead }])

/-! ## Allowed -/

/-- Order 17 gets the apple, and order 18 none. An email is requested for order 17, and sent. -/
theorem sold : Allowed (opened ++ [
    ⟨4, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨6, .call "shop" (some "18"), []⟩,
    ⟨6, .call "mail" none, [handled "mail" "order" 4, set ["request", "mail", "resend", "17"] "thank you"]⟩,
    ⟨8, .answer 7 "200", [set ["answer", "mail", "resend", "17"] "200", remove ["request", "mail", "resend", "17"]]⟩]) := by
  decide

/-- `mail` fails at an order, and tries neither it nor another one again before the next version, also when the stock has
changed. The shop continues, also after a request at which it fails. -/
theorem failed : Allowed (opened ++ [
    ⟨4, .call "shop" (some "13"), [set ["order", "13"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨6, .call "mail" none, [set ["failed", "mail", "order"] "no stock"]⟩,
    ⟨7, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨8, .call "mail" none, []⟩,
    ⟨8, .call "shop" (some "panic"), [set ["failed", "shop"] "panicked"]⟩,
    ⟨9, .call "shop" (some "panic"), []⟩,
    ⟨9, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨11, .deploy two, [deployed two, remove ["failed", "mail", "order"], remove ["failed", "shop"]]⟩,
    ⟨14, .call "mail" none, [handled "mail" "order" 4, set ["request", "mail", "resend", "13"] "thank you"]⟩,
    ⟨16, .call "mail" none, [handled "mail" "order" 9, set ["request", "mail", "resend", "17"] "thank you"]⟩]) := by
  decide

/-- An app that is added begins with the events after its deployment: there is no email for order 17, which is older. -/
theorem added : Allowed [
    ⟨1, .deploy shopOnly, [deployed shopOnly]⟩,
    ⟨2, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨3, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨5, .deploy two, [deployed two, start "mail" "order"]⟩,
    ⟨7, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨8, .call "shop" (some "18"), [set ["order", "18"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨10, .call "mail" none, [handled "mail" "order" 8, set ["request", "mail", "resend", "18"] "thank you"]⟩] := by
  decide

/-- `mail` is removed before its request is answered. The request is removed too, and the answer to it is not published.
Position 11 is not used: another process has opened the log. -/
theorem removed : let without (number : Nat) := { shopOnly with number := number }
  Allowed (opened ++ [
    ⟨4, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨6, .call "mail" none, [handled "mail" "order" 4, set ["request", "mail", "resend", "17"] "thank you"]⟩,
    ⟨8, .deploy (without 2),
      [deployed (without 2), remove ["handled", "mail", "order"], remove ["request", "mail", "resend", "17"]]⟩,
    ⟨11, .answer 7 "200", []⟩,
    ⟨12, .deploy (without 3), [deployed (without 3)]⟩]) := by
  decide

/-- The stock is 1 at position 3, 0 at 5, and 1 again at 6. `audit` handles changes of the stock, and begins after its deployment. -/
def audited : History :=
  let audit := ("audit", ⟨"audit", [["stock"]], []⟩)
  [⟨1, .deploy { one with apps := [shop, audit] }, [deployed { one with apps := [shop, audit] }, start "audit" "stock"]⟩,
    ⟨3, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨4, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨6, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩]

/-- `audit` was off for more than 30 days. The events at 3 and 5 are not current anymore and were deleted, so it continues with
the one at 6. -/
theorem expired : Allowed (audited ++ [⟨7, .call "audit" none (expired := [3, 5]), [handled "audit" "stock" 6]⟩]) := by
  decide

/-- `mail` and `audit` both handle answers. `mail` requests an email for order 17, and handles the answer to it. -/
def answering : Configuration := { one with
  apps := [shop, ("mail", ⟨"mail 1", [["order"], ["answer"]], [["request", "mail", "resend"]]⟩), ("audit", ⟨"audit", [["answer"]], []⟩)] }
def answered : History := [
    ⟨1, .deploy answering, [deployed answering, start "mail" "order", start "mail" "answer", start "audit" "answer"]⟩,
    ⟨5, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨6, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨8, .call "mail" none, [handled "mail" "order" 6, set ["request", "mail", "resend", "17"] "thank you"]⟩,
    ⟨10, .answer 9 "200", [set ["answer", "mail", "resend", "17"] "200", remove ["request", "mail", "resend", "17"]]⟩]
theorem own_answer : Allowed (answered ++ [⟨12, .call "mail" none, [handled "mail" "answer" 10]⟩]) := by
  decide

/-! ## Refused -/

/-- `audit` handles the answer to the request of `mail`. -/
theorem other_answer : Refused answered ⟨12, .call "audit" none, [handled "audit" "answer" 10]⟩ (instead := []) := by
  decide

/-- The event at 6 has the current stock, so `audit` receives it, whatever is deleted. -/
theorem expired_current : Refused audited
    ⟨7, .call "audit" none (expired := [3, 5, 6]), []⟩
    (instead := [handled "audit" "stock" 6]) := by
  decide


/-- Orders 17 and 18 both get the last apple: the call for 18 has read the stock before 17 was accepted. -/
theorem oversold : Refused (opened ++ [
    ⟨4, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩])
    ⟨6, .call "shop" (some "18"), [set ["order", "18"] "apple", set ["stock", "apple"] "0"]⟩
    (instead := []) := by
  decide

/-- An order is in the log without the change of the stock, a part of what the call publishes. -/
theorem partly : Refused opened
    ⟨4, .call "shop" (some "17"), [set ["order", "17"] "apple"]⟩
    (instead := [set ["order", "17"] "apple", set ["stock", "apple"] "0"]) := by
  decide

/-- `mail` handles order 18, but not order 17 before it. -/
theorem skipped : Refused (opened ++ [
    ⟨4, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨6, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩,
    ⟨7, .call "shop" (some "18"), [set ["order", "18"] "apple", set ["stock", "apple"] "0"]⟩])
    ⟨9, .call "mail" none, [handled "mail" "order" 7, set ["request", "mail", "resend", "18"] "thank you"]⟩
    (instead := [handled "mail" "order" 4, set ["request", "mail", "resend", "17"] "thank you"]) := by
  decide

/-- Two hosts have sent the same request, and both publish an answer. -/
theorem answered_twice : Refused (opened ++ [
    ⟨4, .call "shop" (some "17"), [set ["order", "17"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨6, .call "mail" none, [handled "mail" "order" 4, set ["request", "mail", "resend", "17"] "thank you"]⟩,
    ⟨8, .answer 7 "200", [set ["answer", "mail", "resend", "17"] "200", remove ["request", "mail", "resend", "17"]]⟩])
    ⟨10, .answer 7 "200", [set ["answer", "mail", "resend", "17"] "200", remove ["request", "mail", "resend", "17"]]⟩
    (instead := []) := by
  decide

/-- A host that has not received the second configuration still runs the first version of `mail`, which fails. -/
theorem old_version : Refused (opened ++ [
    ⟨4, .call "shop" (some "13"), [set ["order", "13"] "apple", set ["stock", "apple"] "0"]⟩,
    ⟨6, .deploy two, [deployed two]⟩])
    ⟨7, .call "mail" none, [set ["failed", "mail", "order"] "no stock"]⟩
    (instead := [handled "mail" "order" 4, set ["request", "mail", "resend", "13"] "thank you"]) := by
  decide

/-- Two deployments run at the same time, each with the number 2. -/
theorem same_number : Refused (opened ++ [⟨4, .deploy two, [deployed two]⟩])
    ⟨5, .deploy { two with apps := [shop] }, [deployed { two with apps := [shop] }, remove ["handled", "mail", "order"]]⟩
    (instead := []) := by
  decide

/-- Two events have the position 3. -/
theorem same_position : ¬ Allowed (opened ++ [⟨3, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩]) := by
  decide

/-- The configuration does not permit the shop to publish `stock`. -/
theorem not_permitted : Refused [⟨1, .deploy restricted, [deployed restricted]⟩]
    ⟨2, .call "shop" (some "deliver"), [set ["stock", "apple"] "1"]⟩
    (instead := []) := by
  decide

/-! ## Hosts

`switch` handles the state of each host and publishes a step for it. -/

def switching : Configuration :=
  ⟨1, [("server", "system 1")], [("switch", ⟨"switch", [["machine"]], [["step"], ["switched"]]⟩)]⟩

/-- A host publishes its state, the app decides on a step, and the host publishes the state that follows. -/
theorem switched : Valid (fun _ input _ => match input with
      | .event _ ⟨["machine", host], some (.data "not stored")⟩ => .ok [set ["step", host] "copy"]
      | _ => .ok []) [
    ⟨1, .deploy switching, [deployed switching, start "switch" "machine"]⟩,
    ⟨3, .observe "server" [set ["machine", "server"] "not stored"], [set ["machine", "server"] "not stored"]⟩,
    ⟨4, .call "switch" none, [handled "switch" "machine" 3, set ["step", "server"] "copy"]⟩,
    ⟨6, .observe "server" [set ["machine", "server"] "stored"], [set ["machine", "server"] "stored"]⟩] := by
  decide

/-- A host publishes the state of another host. -/
theorem other_host : Refused opened
    ⟨4, .observe "laptop" [set ["machine", "server"] "stored"], [set ["machine", "server"] "stored"]⟩
    (instead := []) := by
  decide

/-- A configuration has two apps that publish steps. -/
def twoSwitches : Configuration := { switching with apps := switching.apps ++ [("other", ⟨"other", [], [["step", "server"]]⟩)] }
theorem two_switches : Refused [] ⟨1, .deploy twoSwitches, [deployed twoSwitches, start "switch" "machine"]⟩
    (instead := []) := by
  decide

end Locket.Examples
