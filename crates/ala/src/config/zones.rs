//! Time zones that the valley server can count the days in: those whose clocks are never
//! changed.
//!
//! The server keeps everything in UTC, and a zone is one number for it. The rules of the
//! others would have to come with a library or from the machine, which may have none.

use crate::domain::UtcOffset;

/// Minutes ahead of UTC and the zones that have stayed there since the beginning of 2026,
/// without any change that is planned. Out of tzdata 2026f.
#[rustfmt::skip]
const STEADY: &[(i32, &str)] = &[
    (-660, "Pacific/Midway Pacific/Niue Pacific/Pago_Pago Pacific/Samoa"),
    (-600, "Pacific/Honolulu Pacific/Johnston Pacific/Rarotonga Pacific/Tahiti"),
    (-570, "Pacific/Marquesas"),
    (-540, "Pacific/Gambier"),
    (-480, "Pacific/Pitcairn"),
    (-420, "America/Creston America/Dawson America/Dawson_Creek America/Fort_Nelson \
      America/Hermosillo America/Mazatlan America/Phoenix America/Whitehorse"),
    (-360, "America/Bahia_Banderas America/Belize America/Chihuahua America/Costa_Rica \
      America/El_Salvador America/Guatemala America/Managua America/Merida \
      America/Mexico_City America/Monterrey America/Regina America/Swift_Current \
      America/Tegucigalpa Pacific/Galapagos"),
    (-300, "America/Atikokan America/Bogota America/Cancun America/Cayman America/Coral_Harbour \
      America/Eirunepe America/Guayaquil America/Jamaica America/Lima America/Panama \
      America/Porto_Acre America/Rio_Branco"),
    (-240, "America/Anguilla America/Antigua America/Aruba America/Barbados America/Blanc-Sablon \
      America/Boa_Vista America/Campo_Grande America/Caracas America/Cuiaba \
      America/Curacao America/Dominica America/Grenada America/Guadeloupe America/Guyana \
      America/Kralendijk America/La_Paz America/Lower_Princes America/Manaus \
      America/Marigot America/Martinique America/Montserrat America/Port_of_Spain \
      America/Porto_Velho America/Puerto_Rico America/Santo_Domingo America/St_Barthelemy \
      America/St_Kitts America/St_Lucia America/St_Thomas America/St_Vincent \
      America/Tortola America/Virgin"),
    (-180, "America/Araguaina America/Argentina/Buenos_Aires America/Argentina/Catamarca \
      America/Argentina/ComodRivadavia America/Argentina/Cordoba America/Argentina/Jujuy \
      America/Argentina/La_Rioja America/Argentina/Mendoza America/Argentina/Rio_Gallegos \
      America/Argentina/Salta America/Argentina/San_Juan America/Argentina/San_Luis \
      America/Argentina/Tucuman America/Argentina/Ushuaia America/Asuncion America/Bahia \
      America/Belem America/Buenos_Aires America/Catamarca America/Cayenne America/Cordoba \
      America/Coyhaique America/Fortaleza America/Jujuy America/Maceio America/Mendoza \
      America/Montevideo America/Paramaribo America/Punta_Arenas America/Recife \
      America/Rosario America/Santarem America/Sao_Paulo Antarctica/Palmer \
      Antarctica/Rothera Atlantic/Stanley"),
    (-120, "America/Noronha Atlantic/South_Georgia"),
    (-60, "Atlantic/Cape_Verde"),
    (0, "Africa/Abidjan Africa/Accra Africa/Bamako Africa/Banjul Africa/Bissau Africa/Conakry \
      Africa/Dakar Africa/Freetown Africa/Lome Africa/Monrovia Africa/Nouakchott \
      Africa/Ouagadougou Africa/Sao_Tome Africa/Timbuktu America/Danmarkshavn \
      Atlantic/Reykjavik Atlantic/St_Helena UTC"),
    (60, "Africa/Algiers Africa/Bangui Africa/Brazzaville Africa/Douala Africa/Kinshasa \
      Africa/Lagos Africa/Libreville Africa/Luanda Africa/Malabo Africa/Ndjamena \
      Africa/Niamey Africa/Porto-Novo Africa/Tunis"),
    (120, "Africa/Blantyre Africa/Bujumbura Africa/Gaborone Africa/Harare Africa/Johannesburg \
      Africa/Juba Africa/Khartoum Africa/Kigali Africa/Lubumbashi Africa/Lusaka \
      Africa/Maputo Africa/Maseru Africa/Mbabane Africa/Tripoli Africa/Windhoek \
      Europe/Kaliningrad"),
    (180, "Africa/Addis_Ababa Africa/Asmara Africa/Asmera Africa/Dar_es_Salaam Africa/Djibouti \
      Africa/Kampala Africa/Mogadishu Africa/Nairobi Antarctica/Syowa Asia/Aden Asia/Amman \
      Asia/Baghdad Asia/Bahrain Asia/Damascus Asia/Istanbul Asia/Kuwait Asia/Qatar \
      Asia/Riyadh Europe/Istanbul Europe/Kirov Europe/Minsk Europe/Moscow \
      Europe/Simferopol Europe/Volgograd Indian/Antananarivo Indian/Comoro Indian/Mayotte"),
    (210, "Asia/Tehran"),
    (240, "Asia/Baku Asia/Dubai Asia/Muscat Asia/Tbilisi Asia/Yerevan Europe/Astrakhan \
      Europe/Samara Europe/Saratov Europe/Ulyanovsk Indian/Mahe Indian/Mauritius \
      Indian/Reunion"),
    (270, "Asia/Kabul"),
    (300, "Antarctica/Mawson Antarctica/Vostok Asia/Almaty Asia/Aqtau Asia/Aqtobe Asia/Ashgabat \
      Asia/Ashkhabad Asia/Atyrau Asia/Dushanbe Asia/Karachi Asia/Oral Asia/Qostanay \
      Asia/Qyzylorda Asia/Samarkand Asia/Tashkent Asia/Yekaterinburg Indian/Kerguelen \
      Indian/Maldives"),
    (330, "Asia/Calcutta Asia/Colombo Asia/Kolkata"),
    (345, "Asia/Kathmandu Asia/Katmandu"),
    (360, "Asia/Bishkek Asia/Dacca Asia/Dhaka Asia/Kashgar Asia/Omsk Asia/Thimbu Asia/Thimphu \
      Asia/Urumqi Indian/Chagos"),
    (390, "Asia/Rangoon Asia/Yangon Indian/Cocos"),
    (420, "Antarctica/Davis Asia/Bangkok Asia/Barnaul Asia/Ho_Chi_Minh Asia/Hovd Asia/Jakarta \
      Asia/Krasnoyarsk Asia/Novokuznetsk Asia/Novosibirsk Asia/Phnom_Penh Asia/Pontianak \
      Asia/Saigon Asia/Tomsk Asia/Vientiane Indian/Christmas"),
    (480, "Antarctica/Casey Asia/Brunei Asia/Choibalsan Asia/Chongqing Asia/Chungking \
      Asia/Harbin Asia/Hong_Kong Asia/Irkutsk Asia/Kuala_Lumpur Asia/Kuching Asia/Macao \
      Asia/Macau Asia/Makassar Asia/Manila Asia/Shanghai Asia/Singapore Asia/Taipei \
      Asia/Ujung_Pandang Asia/Ulaanbaatar Asia/Ulan_Bator Australia/Perth Australia/West"),
    (525, "Australia/Eucla"),
    (540, "Asia/Chita Asia/Dili Asia/Jayapura Asia/Khandyga Asia/Pyongyang Asia/Seoul \
      Asia/Tokyo Asia/Yakutsk Pacific/Palau"),
    (570, "Australia/Darwin Australia/North"),
    (600, "Antarctica/DumontDUrville Asia/Ust-Nera Asia/Vladivostok Australia/Brisbane \
      Australia/Lindeman Australia/Queensland Pacific/Chuuk Pacific/Guam \
      Pacific/Port_Moresby Pacific/Saipan Pacific/Truk Pacific/Yap"),
    (660, "Asia/Magadan Asia/Sakhalin Asia/Srednekolymsk Pacific/Bougainville Pacific/Efate \
      Pacific/Guadalcanal Pacific/Kosrae Pacific/Noumea Pacific/Pohnpei Pacific/Ponape"),
    (720, "Asia/Anadyr Asia/Kamchatka Pacific/Fiji Pacific/Funafuti Pacific/Kwajalein \
      Pacific/Majuro Pacific/Nauru Pacific/Tarawa Pacific/Wake Pacific/Wallis"),
    (780, "Pacific/Apia Pacific/Enderbury Pacific/Fakaofo Pacific/Kanton Pacific/Tongatapu"),
    (840, "Pacific/Kiritimati"),
];

/// Nothing for a zone that changes its clocks or that nobody has written down here.
pub(super) fn offset(name: &str) -> Option<UtcOffset> {
    let has = |(_, names): &&(i32, &str)| names.split(' ').any(|one| one == name);
    let (minutes, _) = STEADY.iter().find(has)?;
    Some(UtcOffset::from_minutes(*minutes))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn zone_has_one_offset() {
        let names = STEADY.iter().flat_map(|(_, names)| names.split(' '));
        let names: Vec<_> = names.collect();
        assert_eq!(names.len(), 326);
        assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), 326);
        assert!(names.iter().all(|one| !one.is_empty()));
        assert!(STEADY.is_sorted_by(|one, other| one.0 < other.0));
    }

    #[test]
    fn clocks_that_are_changed_have_no_offset() {
        let of = |name| offset(name).map(UtcOffset::seconds);
        assert_eq!(of("Asia/Bishkek"), Some(6 * 3600));
        assert_eq!(of("Asia/Almaty"), Some(5 * 3600));
        assert_eq!(of("Asia/Kathmandu"), Some(5 * 3600 + 45 * 60));
        assert_eq!(of("America/Lima"), Some(-5 * 3600));
        assert_eq!(of("UTC"), Some(0));
        for name in [
            "Europe/Zurich",
            "America/Denver",
            "Asia",
            "",
            "Asia/Nowhere",
        ] {
            assert_eq!(of(name), None, "{name}");
        }
    }
}
