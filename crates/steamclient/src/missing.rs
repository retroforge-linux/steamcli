//! Methods steamcli doesn't answer, named when a game calls them.
//!
//! A slot with no implementation returns 0 ("no", "nothing"): a game carries on, but a 0 it
//! needed (an achievement it reads, a leaderboard) goes wrong quietly. Each such slot gets its
//! own function here, which logs `unanswered: <interface>::<method>` the first time a game calls
//! it, so the log says what to implement next. `steamcli game run` gives every game a log
//! (STEAMINRUST_STEAMCLIENT_LOG) and sums these lines up when the game ends.
//!
//! MISS is written out, not generated at build time: 1024 distinct functions, one per slot handed
//! out (a game asks for a few hundred). Past them a slot is the plain, silent `zero`.

use crate::vt::Fp;
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::Mutex;

type Miss = extern "C" fn(*mut c_void) -> usize;

/// (interface, method) of each slot handed out, by its index in MISS.
static NAMES: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
/// Methods already logged: each once per process.
static SAID: Mutex<Option<HashSet<usize>>> = Mutex::new(None);

extern "C" fn miss<const I: usize>(_this: *mut c_void) -> usize {
    note(I);
    0
}

fn note(i: usize) {
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.get_or_insert_with(HashSet::new).insert(i) {
        return;
    }
    drop(said);
    let names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((kind, name)) = names.get(i) {
        crate::log!("unanswered: {kind}::{name} (returns 0)");
    }
}

/// The slot for a method with no implementation: one that names itself when called, while
/// MISS lasts; `fallback` after.
pub fn slot(kind: &str, name: &str, fallback: Fp) -> Fp {
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    let i = names.len();
    if i >= MISS.len() {
        return fallback;
    }
    names.push((kind.to_string(), name.to_string()));
    MISS[i] as Fp
}

#[rustfmt::skip]
static MISS: [Miss; 1024] = [
    miss::<0>, miss::<1>, miss::<2>, miss::<3>, miss::<4>, miss::<5>, miss::<6>, miss::<7>,
    miss::<8>, miss::<9>, miss::<10>, miss::<11>, miss::<12>, miss::<13>, miss::<14>, miss::<15>,
    miss::<16>, miss::<17>, miss::<18>, miss::<19>, miss::<20>, miss::<21>, miss::<22>, miss::<23>,
    miss::<24>, miss::<25>, miss::<26>, miss::<27>, miss::<28>, miss::<29>, miss::<30>, miss::<31>,
    miss::<32>, miss::<33>, miss::<34>, miss::<35>, miss::<36>, miss::<37>, miss::<38>, miss::<39>,
    miss::<40>, miss::<41>, miss::<42>, miss::<43>, miss::<44>, miss::<45>, miss::<46>, miss::<47>,
    miss::<48>, miss::<49>, miss::<50>, miss::<51>, miss::<52>, miss::<53>, miss::<54>, miss::<55>,
    miss::<56>, miss::<57>, miss::<58>, miss::<59>, miss::<60>, miss::<61>, miss::<62>, miss::<63>,
    miss::<64>, miss::<65>, miss::<66>, miss::<67>, miss::<68>, miss::<69>, miss::<70>, miss::<71>,
    miss::<72>, miss::<73>, miss::<74>, miss::<75>, miss::<76>, miss::<77>, miss::<78>, miss::<79>,
    miss::<80>, miss::<81>, miss::<82>, miss::<83>, miss::<84>, miss::<85>, miss::<86>, miss::<87>,
    miss::<88>, miss::<89>, miss::<90>, miss::<91>, miss::<92>, miss::<93>, miss::<94>, miss::<95>,
    miss::<96>, miss::<97>, miss::<98>, miss::<99>, miss::<100>, miss::<101>, miss::<102>, miss::<103>,
    miss::<104>, miss::<105>, miss::<106>, miss::<107>, miss::<108>, miss::<109>, miss::<110>, miss::<111>,
    miss::<112>, miss::<113>, miss::<114>, miss::<115>, miss::<116>, miss::<117>, miss::<118>, miss::<119>,
    miss::<120>, miss::<121>, miss::<122>, miss::<123>, miss::<124>, miss::<125>, miss::<126>, miss::<127>,
    miss::<128>, miss::<129>, miss::<130>, miss::<131>, miss::<132>, miss::<133>, miss::<134>, miss::<135>,
    miss::<136>, miss::<137>, miss::<138>, miss::<139>, miss::<140>, miss::<141>, miss::<142>, miss::<143>,
    miss::<144>, miss::<145>, miss::<146>, miss::<147>, miss::<148>, miss::<149>, miss::<150>, miss::<151>,
    miss::<152>, miss::<153>, miss::<154>, miss::<155>, miss::<156>, miss::<157>, miss::<158>, miss::<159>,
    miss::<160>, miss::<161>, miss::<162>, miss::<163>, miss::<164>, miss::<165>, miss::<166>, miss::<167>,
    miss::<168>, miss::<169>, miss::<170>, miss::<171>, miss::<172>, miss::<173>, miss::<174>, miss::<175>,
    miss::<176>, miss::<177>, miss::<178>, miss::<179>, miss::<180>, miss::<181>, miss::<182>, miss::<183>,
    miss::<184>, miss::<185>, miss::<186>, miss::<187>, miss::<188>, miss::<189>, miss::<190>, miss::<191>,
    miss::<192>, miss::<193>, miss::<194>, miss::<195>, miss::<196>, miss::<197>, miss::<198>, miss::<199>,
    miss::<200>, miss::<201>, miss::<202>, miss::<203>, miss::<204>, miss::<205>, miss::<206>, miss::<207>,
    miss::<208>, miss::<209>, miss::<210>, miss::<211>, miss::<212>, miss::<213>, miss::<214>, miss::<215>,
    miss::<216>, miss::<217>, miss::<218>, miss::<219>, miss::<220>, miss::<221>, miss::<222>, miss::<223>,
    miss::<224>, miss::<225>, miss::<226>, miss::<227>, miss::<228>, miss::<229>, miss::<230>, miss::<231>,
    miss::<232>, miss::<233>, miss::<234>, miss::<235>, miss::<236>, miss::<237>, miss::<238>, miss::<239>,
    miss::<240>, miss::<241>, miss::<242>, miss::<243>, miss::<244>, miss::<245>, miss::<246>, miss::<247>,
    miss::<248>, miss::<249>, miss::<250>, miss::<251>, miss::<252>, miss::<253>, miss::<254>, miss::<255>,
    miss::<256>, miss::<257>, miss::<258>, miss::<259>, miss::<260>, miss::<261>, miss::<262>, miss::<263>,
    miss::<264>, miss::<265>, miss::<266>, miss::<267>, miss::<268>, miss::<269>, miss::<270>, miss::<271>,
    miss::<272>, miss::<273>, miss::<274>, miss::<275>, miss::<276>, miss::<277>, miss::<278>, miss::<279>,
    miss::<280>, miss::<281>, miss::<282>, miss::<283>, miss::<284>, miss::<285>, miss::<286>, miss::<287>,
    miss::<288>, miss::<289>, miss::<290>, miss::<291>, miss::<292>, miss::<293>, miss::<294>, miss::<295>,
    miss::<296>, miss::<297>, miss::<298>, miss::<299>, miss::<300>, miss::<301>, miss::<302>, miss::<303>,
    miss::<304>, miss::<305>, miss::<306>, miss::<307>, miss::<308>, miss::<309>, miss::<310>, miss::<311>,
    miss::<312>, miss::<313>, miss::<314>, miss::<315>, miss::<316>, miss::<317>, miss::<318>, miss::<319>,
    miss::<320>, miss::<321>, miss::<322>, miss::<323>, miss::<324>, miss::<325>, miss::<326>, miss::<327>,
    miss::<328>, miss::<329>, miss::<330>, miss::<331>, miss::<332>, miss::<333>, miss::<334>, miss::<335>,
    miss::<336>, miss::<337>, miss::<338>, miss::<339>, miss::<340>, miss::<341>, miss::<342>, miss::<343>,
    miss::<344>, miss::<345>, miss::<346>, miss::<347>, miss::<348>, miss::<349>, miss::<350>, miss::<351>,
    miss::<352>, miss::<353>, miss::<354>, miss::<355>, miss::<356>, miss::<357>, miss::<358>, miss::<359>,
    miss::<360>, miss::<361>, miss::<362>, miss::<363>, miss::<364>, miss::<365>, miss::<366>, miss::<367>,
    miss::<368>, miss::<369>, miss::<370>, miss::<371>, miss::<372>, miss::<373>, miss::<374>, miss::<375>,
    miss::<376>, miss::<377>, miss::<378>, miss::<379>, miss::<380>, miss::<381>, miss::<382>, miss::<383>,
    miss::<384>, miss::<385>, miss::<386>, miss::<387>, miss::<388>, miss::<389>, miss::<390>, miss::<391>,
    miss::<392>, miss::<393>, miss::<394>, miss::<395>, miss::<396>, miss::<397>, miss::<398>, miss::<399>,
    miss::<400>, miss::<401>, miss::<402>, miss::<403>, miss::<404>, miss::<405>, miss::<406>, miss::<407>,
    miss::<408>, miss::<409>, miss::<410>, miss::<411>, miss::<412>, miss::<413>, miss::<414>, miss::<415>,
    miss::<416>, miss::<417>, miss::<418>, miss::<419>, miss::<420>, miss::<421>, miss::<422>, miss::<423>,
    miss::<424>, miss::<425>, miss::<426>, miss::<427>, miss::<428>, miss::<429>, miss::<430>, miss::<431>,
    miss::<432>, miss::<433>, miss::<434>, miss::<435>, miss::<436>, miss::<437>, miss::<438>, miss::<439>,
    miss::<440>, miss::<441>, miss::<442>, miss::<443>, miss::<444>, miss::<445>, miss::<446>, miss::<447>,
    miss::<448>, miss::<449>, miss::<450>, miss::<451>, miss::<452>, miss::<453>, miss::<454>, miss::<455>,
    miss::<456>, miss::<457>, miss::<458>, miss::<459>, miss::<460>, miss::<461>, miss::<462>, miss::<463>,
    miss::<464>, miss::<465>, miss::<466>, miss::<467>, miss::<468>, miss::<469>, miss::<470>, miss::<471>,
    miss::<472>, miss::<473>, miss::<474>, miss::<475>, miss::<476>, miss::<477>, miss::<478>, miss::<479>,
    miss::<480>, miss::<481>, miss::<482>, miss::<483>, miss::<484>, miss::<485>, miss::<486>, miss::<487>,
    miss::<488>, miss::<489>, miss::<490>, miss::<491>, miss::<492>, miss::<493>, miss::<494>, miss::<495>,
    miss::<496>, miss::<497>, miss::<498>, miss::<499>, miss::<500>, miss::<501>, miss::<502>, miss::<503>,
    miss::<504>, miss::<505>, miss::<506>, miss::<507>, miss::<508>, miss::<509>, miss::<510>, miss::<511>,
    miss::<512>, miss::<513>, miss::<514>, miss::<515>, miss::<516>, miss::<517>, miss::<518>, miss::<519>,
    miss::<520>, miss::<521>, miss::<522>, miss::<523>, miss::<524>, miss::<525>, miss::<526>, miss::<527>,
    miss::<528>, miss::<529>, miss::<530>, miss::<531>, miss::<532>, miss::<533>, miss::<534>, miss::<535>,
    miss::<536>, miss::<537>, miss::<538>, miss::<539>, miss::<540>, miss::<541>, miss::<542>, miss::<543>,
    miss::<544>, miss::<545>, miss::<546>, miss::<547>, miss::<548>, miss::<549>, miss::<550>, miss::<551>,
    miss::<552>, miss::<553>, miss::<554>, miss::<555>, miss::<556>, miss::<557>, miss::<558>, miss::<559>,
    miss::<560>, miss::<561>, miss::<562>, miss::<563>, miss::<564>, miss::<565>, miss::<566>, miss::<567>,
    miss::<568>, miss::<569>, miss::<570>, miss::<571>, miss::<572>, miss::<573>, miss::<574>, miss::<575>,
    miss::<576>, miss::<577>, miss::<578>, miss::<579>, miss::<580>, miss::<581>, miss::<582>, miss::<583>,
    miss::<584>, miss::<585>, miss::<586>, miss::<587>, miss::<588>, miss::<589>, miss::<590>, miss::<591>,
    miss::<592>, miss::<593>, miss::<594>, miss::<595>, miss::<596>, miss::<597>, miss::<598>, miss::<599>,
    miss::<600>, miss::<601>, miss::<602>, miss::<603>, miss::<604>, miss::<605>, miss::<606>, miss::<607>,
    miss::<608>, miss::<609>, miss::<610>, miss::<611>, miss::<612>, miss::<613>, miss::<614>, miss::<615>,
    miss::<616>, miss::<617>, miss::<618>, miss::<619>, miss::<620>, miss::<621>, miss::<622>, miss::<623>,
    miss::<624>, miss::<625>, miss::<626>, miss::<627>, miss::<628>, miss::<629>, miss::<630>, miss::<631>,
    miss::<632>, miss::<633>, miss::<634>, miss::<635>, miss::<636>, miss::<637>, miss::<638>, miss::<639>,
    miss::<640>, miss::<641>, miss::<642>, miss::<643>, miss::<644>, miss::<645>, miss::<646>, miss::<647>,
    miss::<648>, miss::<649>, miss::<650>, miss::<651>, miss::<652>, miss::<653>, miss::<654>, miss::<655>,
    miss::<656>, miss::<657>, miss::<658>, miss::<659>, miss::<660>, miss::<661>, miss::<662>, miss::<663>,
    miss::<664>, miss::<665>, miss::<666>, miss::<667>, miss::<668>, miss::<669>, miss::<670>, miss::<671>,
    miss::<672>, miss::<673>, miss::<674>, miss::<675>, miss::<676>, miss::<677>, miss::<678>, miss::<679>,
    miss::<680>, miss::<681>, miss::<682>, miss::<683>, miss::<684>, miss::<685>, miss::<686>, miss::<687>,
    miss::<688>, miss::<689>, miss::<690>, miss::<691>, miss::<692>, miss::<693>, miss::<694>, miss::<695>,
    miss::<696>, miss::<697>, miss::<698>, miss::<699>, miss::<700>, miss::<701>, miss::<702>, miss::<703>,
    miss::<704>, miss::<705>, miss::<706>, miss::<707>, miss::<708>, miss::<709>, miss::<710>, miss::<711>,
    miss::<712>, miss::<713>, miss::<714>, miss::<715>, miss::<716>, miss::<717>, miss::<718>, miss::<719>,
    miss::<720>, miss::<721>, miss::<722>, miss::<723>, miss::<724>, miss::<725>, miss::<726>, miss::<727>,
    miss::<728>, miss::<729>, miss::<730>, miss::<731>, miss::<732>, miss::<733>, miss::<734>, miss::<735>,
    miss::<736>, miss::<737>, miss::<738>, miss::<739>, miss::<740>, miss::<741>, miss::<742>, miss::<743>,
    miss::<744>, miss::<745>, miss::<746>, miss::<747>, miss::<748>, miss::<749>, miss::<750>, miss::<751>,
    miss::<752>, miss::<753>, miss::<754>, miss::<755>, miss::<756>, miss::<757>, miss::<758>, miss::<759>,
    miss::<760>, miss::<761>, miss::<762>, miss::<763>, miss::<764>, miss::<765>, miss::<766>, miss::<767>,
    miss::<768>, miss::<769>, miss::<770>, miss::<771>, miss::<772>, miss::<773>, miss::<774>, miss::<775>,
    miss::<776>, miss::<777>, miss::<778>, miss::<779>, miss::<780>, miss::<781>, miss::<782>, miss::<783>,
    miss::<784>, miss::<785>, miss::<786>, miss::<787>, miss::<788>, miss::<789>, miss::<790>, miss::<791>,
    miss::<792>, miss::<793>, miss::<794>, miss::<795>, miss::<796>, miss::<797>, miss::<798>, miss::<799>,
    miss::<800>, miss::<801>, miss::<802>, miss::<803>, miss::<804>, miss::<805>, miss::<806>, miss::<807>,
    miss::<808>, miss::<809>, miss::<810>, miss::<811>, miss::<812>, miss::<813>, miss::<814>, miss::<815>,
    miss::<816>, miss::<817>, miss::<818>, miss::<819>, miss::<820>, miss::<821>, miss::<822>, miss::<823>,
    miss::<824>, miss::<825>, miss::<826>, miss::<827>, miss::<828>, miss::<829>, miss::<830>, miss::<831>,
    miss::<832>, miss::<833>, miss::<834>, miss::<835>, miss::<836>, miss::<837>, miss::<838>, miss::<839>,
    miss::<840>, miss::<841>, miss::<842>, miss::<843>, miss::<844>, miss::<845>, miss::<846>, miss::<847>,
    miss::<848>, miss::<849>, miss::<850>, miss::<851>, miss::<852>, miss::<853>, miss::<854>, miss::<855>,
    miss::<856>, miss::<857>, miss::<858>, miss::<859>, miss::<860>, miss::<861>, miss::<862>, miss::<863>,
    miss::<864>, miss::<865>, miss::<866>, miss::<867>, miss::<868>, miss::<869>, miss::<870>, miss::<871>,
    miss::<872>, miss::<873>, miss::<874>, miss::<875>, miss::<876>, miss::<877>, miss::<878>, miss::<879>,
    miss::<880>, miss::<881>, miss::<882>, miss::<883>, miss::<884>, miss::<885>, miss::<886>, miss::<887>,
    miss::<888>, miss::<889>, miss::<890>, miss::<891>, miss::<892>, miss::<893>, miss::<894>, miss::<895>,
    miss::<896>, miss::<897>, miss::<898>, miss::<899>, miss::<900>, miss::<901>, miss::<902>, miss::<903>,
    miss::<904>, miss::<905>, miss::<906>, miss::<907>, miss::<908>, miss::<909>, miss::<910>, miss::<911>,
    miss::<912>, miss::<913>, miss::<914>, miss::<915>, miss::<916>, miss::<917>, miss::<918>, miss::<919>,
    miss::<920>, miss::<921>, miss::<922>, miss::<923>, miss::<924>, miss::<925>, miss::<926>, miss::<927>,
    miss::<928>, miss::<929>, miss::<930>, miss::<931>, miss::<932>, miss::<933>, miss::<934>, miss::<935>,
    miss::<936>, miss::<937>, miss::<938>, miss::<939>, miss::<940>, miss::<941>, miss::<942>, miss::<943>,
    miss::<944>, miss::<945>, miss::<946>, miss::<947>, miss::<948>, miss::<949>, miss::<950>, miss::<951>,
    miss::<952>, miss::<953>, miss::<954>, miss::<955>, miss::<956>, miss::<957>, miss::<958>, miss::<959>,
    miss::<960>, miss::<961>, miss::<962>, miss::<963>, miss::<964>, miss::<965>, miss::<966>, miss::<967>,
    miss::<968>, miss::<969>, miss::<970>, miss::<971>, miss::<972>, miss::<973>, miss::<974>, miss::<975>,
    miss::<976>, miss::<977>, miss::<978>, miss::<979>, miss::<980>, miss::<981>, miss::<982>, miss::<983>,
    miss::<984>, miss::<985>, miss::<986>, miss::<987>, miss::<988>, miss::<989>, miss::<990>, miss::<991>,
    miss::<992>, miss::<993>, miss::<994>, miss::<995>, miss::<996>, miss::<997>, miss::<998>, miss::<999>,
    miss::<1000>, miss::<1001>, miss::<1002>, miss::<1003>, miss::<1004>, miss::<1005>, miss::<1006>, miss::<1007>,
    miss::<1008>, miss::<1009>, miss::<1010>, miss::<1011>, miss::<1012>, miss::<1013>, miss::<1014>, miss::<1015>,
    miss::<1016>, miss::<1017>, miss::<1018>, miss::<1019>, miss::<1020>, miss::<1021>, miss::<1022>, miss::<1023>,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_slot_names_its_method_once() {
        let a = slot("ISteamTest", "First", std::ptr::null());
        let b = slot("ISteamTest", "Second", std::ptr::null());
        assert_ne!(a, b);
        let f: Miss = unsafe { std::mem::transmute(b) };
        assert_eq!(f(std::ptr::null_mut()), 0);
        assert_eq!(f(std::ptr::null_mut()), 0);
        let i = NAMES
            .lock()
            .unwrap()
            .iter()
            .position(|(_, n)| n == "Second")
            .unwrap();
        assert!(SAID.lock().unwrap().as_ref().unwrap().contains(&i));
    }
}
