//! What USB shows of the modem, next to what the mobile network shows of itself: which services it
//! has, what its programs asked for, and how the way to it is.
use super::super::handoff::FILES;
use super::super::report::page;
use super::super::shared::write;
use super::Driver;

impl Driver {
    pub fn show(&self, now: u64) {
        let (link, said, page) = (self.link.borrow(), &self.said, page());
        let flags = [link.counts.no_room, link.counts.full, said.confirms.get()];
        let flags = flags.into_iter().zip(17..).fold(0, |all, (flag, bit)| all | (flag as u32) << bit);
        if !self.network.borrow_mut().show(page, flags | link.free().min(0xff) << 24, now, self) {
            return;
        }
        let to = &page.cell;
        let (services, files, memory) = (self.services.borrow(), self.files.borrow(), self.memory.borrow());
        let server = &files.server;
        let [whole, bytes, _] = server.written();
        let marks = [
            server.wifi_done,
            server.wifi_begun != 0,
            said.notifier.get().is_some(),
            said.listens.get(),
            said.asked.get(),
            said.told.get(),
            files.dropped,
        ];
        // Wi-Fi's program: how much of it the modem read, and how far it is.
        let places = [20, 21, 27, 28, 29, 30, 31];
        let marks = marks.into_iter().zip(places).fold(0, |all, (mark, bit)| all | (mark as u32) << bit);
        let program = server.wifi_blocks.min(0xfff) << 8 | (self.firmware.borrow().stage as u32) << 22;
        to.tftp_rw_files.set(whole & 0xff | program | marks);
        to.tftp_rw_bytes.set(bytes & 0xffff | server.marks() << 16);
        if page.files.magic.get() == FILES {
            page.files.runtime_hits.set(server.hits);
            page.files.runtime_hit_mask.set(server.hit_mask);
        }
        server.tell(&page.cell_diagnosis);
        to.memshare_non1.set(memory.others);
        to.memshare_diag.set(memory.diagnosis());
        to.memshare_last_bytes.set(memory.wanted);
        to.rmtfs_diag.set(self.storage.borrow().diagnosis());
        to.qrtr_services_seen.set(services.seen);
        to.qrtr_del_seen.set(services.gone);
        to.qrtr_svc_mask_lo.set(services.numbers);
        to.qrtr_extra_svcs.iter().zip(services.large).for_each(|(to, number)| to.set(number));
        to.qrtr_drop_diag.set(services.dropped() | link.counts.others << 24);
        to.qrtr_lookup_diag.set(services.lookups());
        to.glink_cont_frames.set(self.inbox.borrow().pieces);
        write(link.counts.other.get(), &to.glink_other_ch);
        write(self.end.borrow().line.get(), &to.crash_reason);
    }
}
