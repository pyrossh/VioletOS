//! The filters the modem wants on what goes to it: which packet goes which way. They come in a
//! message, and the data path reads them from memory in a form of its own.
use super::super::qmi::{u16_at, u32_at, Values};
use super::chip::{table, EMPTY, HASHES, V4_FILTERS, V6_FILTERS};
use super::rings::{clear, put, seen, SCRATCH};
use super::Data;

/// So many are taken from one message.
pub const MOST: usize = 16;
/// The routes a filter's packets take if it does not say.
const USUAL_ROUTES: u32 = 8;
/// The bytes of a filter's tests, and behind them of what happens to a packet that passes them.
const TESTS: usize = 150;
const WAY: usize = 14;

/// One filter as the modem writes it.
#[derive(Clone, Copy)]
pub struct Filter<'a> {
    /// The modem's number for it, if the message has any.
    pub number: u32,
    /// Its number in what the data path says of a packet, if the modem chose it.
    pub id: Option<u32>,
    /// 0: IPv4, 1: IPv6.
    version: u32,
    tests: &'a [u8],
    way: &'a [u8],
}
/// All of a message's filters. None if a list of them is longer than its value.
pub fn read(values: Values<'_>) -> Option<impl Iterator<Item = Filter<'_>> + Clone> {
    // Those of the later lists have an id, and no number.
    let lists = values.filter_map(|(kind, value)| {
        let (count, filters) = value.split_first()?;
        matches!(kind, 0x10 | 0x15 | 0x16).then_some((kind != 0x10, *count as usize, filters))
    });
    let bytes = |has_id: bool| if has_id { 4 + TESTS + WAY + 5 } else { 8 + TESTS + WAY };
    if lists.clone().any(|(has_id, count, filters)| count * bytes(has_id) > filters.len()) {
        return None;
    }
    let one = |has_id: bool, filter| {
        let (numbers, rest): (&[u8], &[u8]) = <[u8]>::split_at(filter, if has_id { 4 } else { 8 });
        let (tests, way) = rest.split_at(TESTS);
        Some(Filter {
            number: if has_id { 0 } else { u32_at(numbers, 0)? },
            id: if has_id { Some(u32_at(way, WAY)?) } else { None },
            version: u32_at(numbers, numbers.len() - 4)?,
            tests,
            way,
        })
    };
    let filters = lists.flat_map(move |(has_id, count, filters)| {
        filters.chunks_exact(bytes(has_id)).take(count).filter_map(move |filter| one(has_id, filter))
    });
    Some(filters.take(MOST))
}

impl Filter<'_> {
    /// As the data path reads it: a head, what each test looks at, and a mask and a value for
    /// those that have them. The words, and how many.
    fn write(&self, handle: u32) -> Option<([u64; 6], usize)> {
        let (tests, way) = (self.tests, self.way);
        let (mut words, mut masks) = ([0; 6], 0);
        let (mut kinds, mut looks, mut look) = (0u64, 0u64, 0);
        let mut test = |kind: u32, at: u8| {
            kinds |= 1 << kind;
            looks |= (at as u64) << (look * 8);
            look += 1;
        };
        let wanted = u16_at(tests, 0)?;
        if tests[2] != 0 || wanted & 1 != 0 {
            test(0, tests[3]);
        }
        if tests[4] != 0 || wanted & 2 != 0 {
            test(1, tests[5]);
        }
        // Tests of a word: in the packet, behind its header, and in what came with it.
        let list = |count: usize, from: usize| (0..tests[count].min(2) as usize).map(move |i| from + i * 9);
        for at in list(17, 18).chain(list(53, 54)).chain((tests[139] != 0).then_some(140)).take(4) {
            test([5, 6, 3, 4][masks], tests[at]);
            words[2 + masks] = (u32_at(tests, at + 1)? as u64) << 32 | u32_at(tests, at + 5)? as u64;
            masks += 1;
        }
        let mut count = 2 + masks;
        if look == 0 {
            // Every packet: one test of nothing.
            (kinds, count) = (1 << 5, 3);
        }
        let routes = if way[4] != 0 { u32_at(way, 5)? & 0x1f } else { USUAL_ROUTES };
        let id = self.id.unwrap_or(handle) & 0x3ff;
        words[0] = kinds | (way[0] as u64 & 3) << 16 | (routes as u64) << 21 | 1 << 26 | (id as u64) << 32;
        words[1] = looks;
        Some((words, count))
    }
}

impl Data {
    /// Have the data path use these filters. `first` is the first one's handle. Without any, it
    /// gives up those it has.
    pub fn filter<'a>(&mut self, filters: impl Iterator<Item = Filter<'a>> + Clone, first: u32) {
        if !self.clock || !self.now.runs {
            return;
        }
        /// In the scratch memory: the commands, and the tables' places as they are copied.
        const COMMANDS: usize = 0xc0;
        const PLACES: usize = 0x3800;
        let none = filters.clone().next().is_none();
        let (mut commands, mut count, mut changed) = ([(0, 0); 3], 0, 0);
        for (version, (list, to)) in [(0x1800, V4_FILTERS), (0x2800, V6_FILTERS)].into_iter().enumerate() {
            let mut at = list;
            for (i, filter) in filters.clone().enumerate().filter(|(_, filter)| filter.version == version as u32) {
                let Some((words, count)) = filter.write(first.wrapping_add(i as u32)) else { continue };
                put(SCRATCH + at, &words[..count]);
                at += count * 8;
            }
            if at > list {
                // The end, and what the data path reads ahead of it.
                clear(SCRATCH + at, 264);
            } else if !none {
                continue;
            }
            let (command, place) = (COMMANDS + count * 0x20, PLACES + version * 8);
            put(SCRATCH + place, &[table(if at > list { list } else { EMPTY })]);
            put(SCRATCH + command, &[8 << 16 | self.local(to + 16) << 32, seen(SCRATCH + place)]);
            commands[count] = (0x13, command);
            count += 1;
            changed |= 1 << (version * 4);
        }
        if count > 0 {
            let command = COMMANDS + count * 0x20;
            put(SCRATCH + command, &[(HASHES as u64) << 16 | changed << 32, changed]);
            commands[count] = (0xc, command);
            self.now.filtered |= self.commands.run(&commands[..=count]);
        }
    }
}
