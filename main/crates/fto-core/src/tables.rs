// Cancellation never publishes an incomplete transition table to RAM.
use crate::{
    FtoCoord, FtoCubie,
    coord::{
        CENTER_COUNT, CENTER2_COUNT, CENTER2_COUNTS, CENTER3_COUNT, CENTER3_COUNTS, CORNER_COUNT,
        EDGE_CHOICE_COUNT, EDGE3_COUNT, EDGE3_COUNTS, EDGE4_COUNT, EDGE4_COUNTS,
        apply_choice6_bitmap, apply_color_perm, rank_center_colors, rank_choice6, rank_corner,
        rank_multiset_colors, unrank_center_colors, unrank_choice6, unrank_corner,
        unrank_multiset_colors,
    },
    moves::{MOVE_COUNT, Move, move_cubies},
};
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const CACHE_MAGIC: &[u8; 16] = b"FTO_TRANS_V5\0\0\0\0";
pub type TransitionReporter<'a> = dyn Fn(&str, usize, usize) + Send + Sync + 'a;
const TRANSITION_PROGRESS_INTERVAL: usize = 4096;
const CORNER_TRANSITION_PROGRESS_INTERVAL: usize = 80;
const TRANSITION_PROGRESS_TOTAL: usize = 1_000_000;
const CORNER_TRANSITION_PROGRESS_WEIGHT: usize = 520_000;

fn transition_progress_weight(done: usize, total: usize, weight: usize) -> usize {
    if done >= total {
        return weight;
    }
    // WebAssembly uses 32-bit usize. These products exceed u32 even for
    // the corner table, making progress wrap backwards during a normal build.
    ((done as u64 * weight as u64) / total as u64) as usize
}

#[derive(Debug)]
pub struct TransitionTables {
    corner: Vec<[u16; MOVE_COUNT]>,
    edge_choice: Vec<[u16; MOVE_COUNT]>,
    edge3: Vec<[u16; MOVE_COUNT]>,
    edge4: Vec<[u32; MOVE_COUNT]>,
    uf_center: Vec<[u32; MOVE_COUNT]>,
    rl_center: Vec<[u32; MOVE_COUNT]>,
    uf_center2: Vec<[u16; MOVE_COUNT]>,
    uf_center3: Vec<[u16; MOVE_COUNT]>,
    rl_center2: Vec<[u16; MOVE_COUNT]>,
    rl_center3: Vec<[u16; MOVE_COUNT]>,
}

impl TransitionTables {
    #[cfg(test)]
    pub(crate) fn add_ru_search_transitions_for_tests(&mut self) {
        self.add_search_transitions_for_tests(&[Move::R, Move::Rp, Move::U, Move::Up]);
    }

    #[cfg(test)]
    pub(crate) fn add_search_transitions_for_tests(&mut self, allowed: &[Move]) {
        let moves = move_cubies();
        self.edge_choice = build_edge_choice_table(&moves, None).unwrap();
        let root = FtoCoord::solved();
        for (table, is_uf, start) in [
            (&mut self.uf_center, true, root.uf_center),
            (&mut self.rl_center, false, root.rl_center),
        ] {
            *table = vec![[0; MOVE_COUNT]; CENTER_COUNT];
            let mut seen = vec![false; CENTER_COUNT];
            let mut queue = vec![start];
            seen[start as usize] = true;
            let mut head = 0;
            while head < queue.len() {
                let value = queue[head];
                head += 1;
                let colors = unrank_center_colors(value);
                for &mv in allowed {
                    let permutation = if is_uf {
                        &moves[mv.idx()].uf
                    } else {
                        &moves[mv.idx()].rl
                    };
                    let next = rank_center_colors(&apply_color_perm(&colors, permutation));
                    table[value as usize][mv.idx()] = next;
                    if !seen[next as usize] {
                        seen[next as usize] = true;
                        queue.push(next);
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn solver_components_for_tests() -> Self {
        let mut tables = Self::corner_only_for_tests();
        let moves = move_cubies();
        tables.edge3 =
            build_color_table_u16(&moves, EdgeOrCenterOrbit::Edge, &EDGE3_COUNTS, None).unwrap();
        tables.uf_center3 =
            build_color_table_u16(&moves, EdgeOrCenterOrbit::UfCenter, &CENTER3_COUNTS, None)
                .unwrap();
        tables
    }

    #[cfg(test)]
    pub(crate) fn corner_only_for_tests() -> Self {
        Self {
            corner: build_corner_table(&move_cubies(), None).unwrap(),
            edge_choice: Vec::new(),
            edge3: Vec::new(),
            edge4: Vec::new(),
            uf_center: Vec::new(),
            rl_center: Vec::new(),
            uf_center2: Vec::new(),
            uf_center3: Vec::new(),
            rl_center2: Vec::new(),
            rl_center3: Vec::new(),
        }
    }

    #[must_use]
    pub fn build() -> Self {
        Self::build_reporting(None)
    }

    #[must_use]
    pub fn build_reporting(report: Option<&TransitionReporter<'_>>) -> Self {
        Self::build_cancellable(report, None).expect("uncancelled transition build")
    }

    pub fn build_cancellable(
        report: Option<&TransitionReporter<'_>>,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Self> {
        check_cancel(cancel)?;
        let moves = move_cubies();
        let remaining_rows = EDGE_CHOICE_COUNT
            + EDGE3_COUNT
            + EDGE4_COUNT
            + CENTER_COUNT
            + CENTER_COUNT
            + CENTER2_COUNT
            + CENTER3_COUNT
            + CENTER2_COUNT
            + CENTER3_COUNT;
        let remaining_weight = TRANSITION_PROGRESS_TOTAL - CORNER_TRANSITION_PROGRESS_WEIGHT;
        let weight_for_rows =
            |rows: usize| transition_progress_weight(rows, remaining_rows, remaining_weight);
        let report_progress = |name: &str,
                               completed_before: usize,
                               table_weight: usize,
                               local_done: usize,
                               local_total: usize|
         -> io::Result<()> {
            check_cancel(cancel)?;
            let weighted_local = transition_progress_weight(local_done, local_total, table_weight);
            if let Some(report) = report {
                report(
                    name,
                    completed_before + weighted_local,
                    TRANSITION_PROGRESS_TOTAL,
                );
            }
            check_cancel(cancel)
        };
        if let Some(report) = report {
            report("corner", 0, TRANSITION_PROGRESS_TOTAL);
        }

        let corner = {
            let before = 0;
            let mut progress = |done| {
                report_progress(
                    "corner",
                    before,
                    CORNER_TRANSITION_PROGRESS_WEIGHT,
                    done,
                    CORNER_COUNT,
                )
            };
            let table = build_corner_table(&moves, Some(&mut progress))?;
            table
        };
        let mut completed = CORNER_TRANSITION_PROGRESS_WEIGHT;
        let edge_choice = {
            let before = completed;
            let weight = weight_for_rows(EDGE_CHOICE_COUNT);
            let mut progress =
                |done| report_progress("edge-choice", before, weight, done, EDGE_CHOICE_COUNT);
            let table = build_edge_choice_table(&moves, Some(&mut progress))?;
            completed += weight;
            table
        };
        let edge3 = {
            let before = completed;
            let weight = weight_for_rows(EDGE3_COUNT);
            let mut progress = |done| report_progress("edge3", before, weight, done, EDGE3_COUNT);
            let table = build_color_table_u16(
                &moves,
                EdgeOrCenterOrbit::Edge,
                &EDGE3_COUNTS,
                Some(&mut progress),
            )?;
            completed += weight;
            table
        };
        let edge4 = {
            let before = completed;
            let weight = weight_for_rows(EDGE4_COUNT);
            let mut progress = |done| report_progress("edge4", before, weight, done, EDGE4_COUNT);
            let table = build_color_table_u32(
                &moves,
                EdgeOrCenterOrbit::Edge,
                &EDGE4_COUNTS,
                Some(&mut progress),
            )?;
            completed += weight;
            table
        };
        let uf_center = {
            let before = completed;
            let weight = weight_for_rows(CENTER_COUNT);
            let mut progress =
                |done| report_progress("uf-center", before, weight, done, CENTER_COUNT);
            let table = build_center_table(&moves, CenterOrbit::Uf, Some(&mut progress))?;
            completed += weight;
            table
        };
        let rl_center = {
            let before = completed;
            let weight = weight_for_rows(CENTER_COUNT);
            let mut progress =
                |done| report_progress("rl-center", before, weight, done, CENTER_COUNT);
            let table = build_center_table(&moves, CenterOrbit::Rl, Some(&mut progress))?;
            completed += weight;
            table
        };
        let uf_center2 = {
            let before = completed;
            let weight = weight_for_rows(CENTER2_COUNT);
            let mut progress =
                |done| report_progress("uf-center2", before, weight, done, CENTER2_COUNT);
            let table = build_color_table_u16(
                &moves,
                EdgeOrCenterOrbit::UfCenter,
                &CENTER2_COUNTS,
                Some(&mut progress),
            )?;
            completed += weight;
            table
        };
        let uf_center3 = {
            let before = completed;
            let weight = weight_for_rows(CENTER3_COUNT);
            let mut progress =
                |done| report_progress("uf-center3", before, weight, done, CENTER3_COUNT);
            let table = build_color_table_u16(
                &moves,
                EdgeOrCenterOrbit::UfCenter,
                &CENTER3_COUNTS,
                Some(&mut progress),
            )?;
            completed += weight;
            table
        };
        let rl_center2 = {
            let before = completed;
            let weight = weight_for_rows(CENTER2_COUNT);
            let mut progress =
                |done| report_progress("rl-center2", before, weight, done, CENTER2_COUNT);
            let table = build_color_table_u16(
                &moves,
                EdgeOrCenterOrbit::RlCenter,
                &CENTER2_COUNTS,
                Some(&mut progress),
            )?;
            completed += weight;
            table
        };
        let rl_center3 = {
            let before = completed;
            let mut progress = |done| {
                report_progress(
                    "rl-center3",
                    before,
                    TRANSITION_PROGRESS_TOTAL - before,
                    done,
                    CENTER3_COUNT,
                )
            };
            let table = build_color_table_u16(
                &moves,
                EdgeOrCenterOrbit::RlCenter,
                &CENTER3_COUNTS,
                Some(&mut progress),
            )?;
            table
        };
        Ok(Self {
            corner,
            edge_choice,
            edge3,
            edge4,
            uf_center,
            rl_center,
            uf_center2,
            uf_center3,
            rl_center2,
            rl_center3,
        })
    }

    pub fn load_or_build(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::load_or_build_reporting(path, None)
    }

    pub fn load_or_build_reporting(
        path: impl AsRef<Path>,
        report: Option<&TransitionReporter<'_>>,
    ) -> io::Result<Self> {
        Self::load_or_build_cancellable(path, report, None)
    }

    pub fn load_or_build_cancellable(
        path: impl AsRef<Path>,
        report: Option<&TransitionReporter<'_>>,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Self> {
        check_cancel(cancel)?;
        let path = path.as_ref();
        match Self::load_cancellable(path, report, cancel) {
            Ok(tables) => Ok(tables),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Err(error),
            Err(_) => {
                let tables = Self::build_cancellable(report, cancel)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                tables.save_cancellable(path, report, cancel)?;
                Ok(tables)
            }
        }
    }

    pub fn save(&self, path: impl AsRef<Path>) -> io::Result<()> {
        self.save_reporting(path, None)
    }

    pub fn save_reporting(
        &self,
        path: impl AsRef<Path>,
        report: Option<&TransitionReporter<'_>>,
    ) -> io::Result<()> {
        self.save_cancellable(path, report, None)
    }

    pub fn save_cancellable(
        &self,
        path: impl AsRef<Path>,
        report: Option<&TransitionReporter<'_>>,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<()> {
        check_cancel(cancel)?;
        let pending = crate::cache_file::CacheWrite::new(path.as_ref())?;
        let mut writer = BufWriter::new(File::create(pending.path())?);
        let total_rows = self.corner.len()
            + self.edge_choice.len()
            + self.edge3.len()
            + self.edge4.len()
            + self.uf_center.len()
            + self.rl_center.len()
            + self.uf_center2.len()
            + self.uf_center3.len()
            + self.rl_center2.len()
            + self.rl_center3.len();
        let mut written_rows = 0_usize;
        let report_rows = |written_rows: usize| {
            if let Some(report) = report {
                report("saving transition tables", written_rows, total_rows.max(1));
            }
        };
        check_cancel(cancel)?;
        report_rows(0);
        writer.write_all(CACHE_MAGIC)?;
        write_u32(&mut writer, self.corner.len() as u32)?;
        write_u32(&mut writer, self.edge_choice.len() as u32)?;
        write_u32(&mut writer, self.edge3.len() as u32)?;
        write_u32(&mut writer, self.edge4.len() as u32)?;
        write_u32(&mut writer, self.uf_center.len() as u32)?;
        write_u32(&mut writer, self.rl_center.len() as u32)?;
        write_u32(&mut writer, self.uf_center2.len() as u32)?;
        write_u32(&mut writer, self.uf_center3.len() as u32)?;
        write_u32(&mut writer, self.rl_center2.len() as u32)?;
        write_u32(&mut writer, self.rl_center3.len() as u32)?;

        for row in &self.corner {
            for &value in row {
                writer.write_all(&value.to_le_bytes())?;
            }
            written_rows += 1;
            if written_rows % 4096 == 0 {
                check_cancel(cancel)?;
                report_rows(written_rows);
            }
        }
        for row in &self.edge_choice {
            for &value in row {
                writer.write_all(&value.to_le_bytes())?;
            }
            written_rows += 1;
            if written_rows % 4096 == 0 {
                check_cancel(cancel)?;
                report_rows(written_rows);
            }
        }
        for row in &self.edge3 {
            for &value in row {
                writer.write_all(&value.to_le_bytes())?;
            }
            written_rows += 1;
            if written_rows % 4096 == 0 {
                check_cancel(cancel)?;
                report_rows(written_rows);
            }
        }
        for row in &self.edge4 {
            for &value in row {
                writer.write_all(&value.to_le_bytes())?;
            }
            written_rows += 1;
            if written_rows % 4096 == 0 {
                check_cancel(cancel)?;
                report_rows(written_rows);
            }
        }
        for table in [&self.uf_center, &self.rl_center] {
            for row in table {
                for &value in row {
                    writer.write_all(&value.to_le_bytes())?;
                }
                written_rows += 1;
                if written_rows % 4096 == 0 {
                    check_cancel(cancel)?;
                    report_rows(written_rows);
                }
            }
        }
        for table in [
            &self.uf_center2,
            &self.uf_center3,
            &self.rl_center2,
            &self.rl_center3,
        ] {
            for row in table {
                for &value in row {
                    writer.write_all(&value.to_le_bytes())?;
                }
                written_rows += 1;
                if written_rows % 4096 == 0 {
                    check_cancel(cancel)?;
                    report_rows(written_rows);
                }
            }
        }
        report_rows(total_rows);
        writer.flush()?;
        check_cancel(cancel)?;
        drop(writer);
        pending.commit()
    }

    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::load_reporting(path, None)
    }

    pub fn load_reporting(
        path: impl AsRef<Path>,
        report: Option<&TransitionReporter<'_>>,
    ) -> io::Result<Self> {
        Self::load_cancellable(path, report, None)
    }

    pub fn load_cancellable(
        path: impl AsRef<Path>,
        report: Option<&TransitionReporter<'_>>,
        cancel: Option<&AtomicBool>,
    ) -> io::Result<Self> {
        check_cancel(cancel)?;
        let mut reader = BufReader::new(File::open(path)?);
        let mut magic = [0; 16];
        reader.read_exact(&mut magic)?;
        if &magic != CACHE_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "transition cache magic mismatch",
            ));
        }
        let corner_len = read_u32(&mut reader)? as usize;
        let edge_choice_len = read_u32(&mut reader)? as usize;
        let edge3_len = read_u32(&mut reader)? as usize;
        let edge4_len = read_u32(&mut reader)? as usize;
        let uf_len = read_u32(&mut reader)? as usize;
        let rl_len = read_u32(&mut reader)? as usize;
        let uf2_len = read_u32(&mut reader)? as usize;
        let uf3_len = read_u32(&mut reader)? as usize;
        let rl2_len = read_u32(&mut reader)? as usize;
        let rl3_len = read_u32(&mut reader)? as usize;
        if corner_len != CORNER_COUNT
            || edge_choice_len != EDGE_CHOICE_COUNT
            || edge3_len != EDGE3_COUNT
            || edge4_len != EDGE4_COUNT
            || uf_len != CENTER_COUNT
            || rl_len != CENTER_COUNT
            || uf2_len != CENTER2_COUNT
            || uf3_len != CENTER3_COUNT
            || rl2_len != CENTER2_COUNT
            || rl3_len != CENTER3_COUNT
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "transition cache dimensions mismatch",
            ));
        }
        let total_rows = corner_len
            + edge_choice_len
            + edge3_len
            + edge4_len
            + uf_len
            + rl_len
            + uf2_len
            + uf3_len
            + rl2_len
            + rl3_len;
        let mut read_rows = 0_usize;
        let report_rows = |read_rows: usize| {
            if let Some(report) = report {
                report("loading transition tables", read_rows, total_rows.max(1));
            }
        };
        check_cancel(cancel)?;
        report_rows(0);

        let mut corner = vec![[0; MOVE_COUNT]; CORNER_COUNT];
        for row in &mut corner {
            for value in row {
                let mut bytes = [0; 2];
                reader.read_exact(&mut bytes)?;
                *value = u16::from_le_bytes(bytes);
            }
            read_rows += 1;
            if read_rows % 4096 == 0 {
                check_cancel(cancel)?;
                report_rows(read_rows);
            }
        }

        let mut edge_choice = vec![[0; MOVE_COUNT]; EDGE_CHOICE_COUNT];
        for row in &mut edge_choice {
            for value in row {
                let mut bytes = [0; 2];
                reader.read_exact(&mut bytes)?;
                *value = u16::from_le_bytes(bytes);
            }
            read_rows += 1;
            if read_rows % 4096 == 0 {
                check_cancel(cancel)?;
                report_rows(read_rows);
            }
        }

        let mut edge3 = vec![[0; MOVE_COUNT]; EDGE3_COUNT];
        for row in &mut edge3 {
            for value in row {
                let mut bytes = [0; 2];
                reader.read_exact(&mut bytes)?;
                *value = u16::from_le_bytes(bytes);
            }
            read_rows += 1;
            if read_rows % 4096 == 0 {
                check_cancel(cancel)?;
                report_rows(read_rows);
            }
        }

        let mut edge4 = vec![[0; MOVE_COUNT]; EDGE4_COUNT];
        for row in &mut edge4 {
            for value in row {
                let mut bytes = [0; 4];
                reader.read_exact(&mut bytes)?;
                *value = u32::from_le_bytes(bytes);
            }
            read_rows += 1;
            if read_rows % 4096 == 0 {
                check_cancel(cancel)?;
                report_rows(read_rows);
            }
        }

        let mut uf_center = vec![[0; MOVE_COUNT]; CENTER_COUNT];
        let mut rl_center = vec![[0; MOVE_COUNT]; CENTER_COUNT];
        for table in [&mut uf_center, &mut rl_center] {
            for row in table {
                for value in row {
                    let mut bytes = [0; 4];
                    reader.read_exact(&mut bytes)?;
                    *value = u32::from_le_bytes(bytes);
                }
                read_rows += 1;
                if read_rows % 4096 == 0 {
                    check_cancel(cancel)?;
                    report_rows(read_rows);
                }
            }
        }

        let mut uf_center2 = vec![[0; MOVE_COUNT]; CENTER2_COUNT];
        let mut uf_center3 = vec![[0; MOVE_COUNT]; CENTER3_COUNT];
        let mut rl_center2 = vec![[0; MOVE_COUNT]; CENTER2_COUNT];
        let mut rl_center3 = vec![[0; MOVE_COUNT]; CENTER3_COUNT];
        for table in [
            &mut uf_center2,
            &mut uf_center3,
            &mut rl_center2,
            &mut rl_center3,
        ] {
            for row in table {
                for value in row {
                    let mut bytes = [0; 2];
                    reader.read_exact(&mut bytes)?;
                    *value = u16::from_le_bytes(bytes);
                }
                read_rows += 1;
                if read_rows % 4096 == 0 {
                    check_cancel(cancel)?;
                    report_rows(read_rows);
                }
            }
        }
        report_rows(total_rows);

        Ok(Self {
            corner,
            edge_choice,
            edge3,
            edge4,
            uf_center,
            rl_center,
            uf_center2,
            uf_center3,
            rl_center2,
            rl_center3,
        })
    }

    #[must_use]
    pub fn apply(&self, coord: FtoCoord, mv: Move) -> FtoCoord {
        let move_idx = mv.idx();
        let edge = coord.edge;
        FtoCoord {
            corner: self.corner[usize::from(coord.corner)][move_idx],
            edge: crate::coord::EdgeCoord {
                e0: self.edge_choice[usize::from(edge.e0)][move_idx],
                e1: self.edge_choice[usize::from(edge.e1)][move_idx],
                e2: self.edge_choice[usize::from(edge.e2)][move_idx],
                e3: self.edge_choice[usize::from(edge.e3)][move_idx],
            },
            edge3: self.edge3[usize::from(coord.edge3)][move_idx],
            edge4: self.edge4[coord.edge4 as usize][move_idx],
            uf_center: self.uf_center[coord.uf_center as usize][move_idx],
            rl_center: self.rl_center[coord.rl_center as usize][move_idx],
            uf_center2: self.uf_center2[usize::from(coord.uf_center2)][move_idx],
            uf_center3: self.uf_center3[usize::from(coord.uf_center3)][move_idx],
            rl_center2: self.rl_center2[usize::from(coord.rl_center2)][move_idx],
            rl_center3: self.rl_center3[usize::from(coord.rl_center3)][move_idx],
            ll_uf_center_a: self.uf_center3[usize::from(coord.ll_uf_center_a)][move_idx],
            ll_uf_center_b: self.uf_center3[usize::from(coord.ll_uf_center_b)][move_idx],
        }
    }

    #[must_use]
    pub fn corner_move(&self, idx: u16, mv: Move) -> u16 {
        self.corner[usize::from(idx)][mv.idx()]
    }

    #[must_use]
    pub fn edge_choice_move(&self, idx: u16, mv: Move) -> u16 {
        self.edge_choice[usize::from(idx)][mv.idx()]
    }

    #[must_use]
    pub fn edge3_move(&self, idx: u16, mv: Move) -> u16 {
        self.edge3[usize::from(idx)][mv.idx()]
    }

    #[must_use]
    pub fn edge4_move(&self, idx: u32, mv: Move) -> u32 {
        self.edge4[idx as usize][mv.idx()]
    }

    #[must_use]
    pub fn uf_center_move(&self, idx: u32, mv: Move) -> u32 {
        self.uf_center[idx as usize][mv.idx()]
    }

    #[must_use]
    pub fn rl_center_move(&self, idx: u32, mv: Move) -> u32 {
        self.rl_center[idx as usize][mv.idx()]
    }

    #[must_use]
    pub fn uf_center2_move(&self, idx: u16, mv: Move) -> u16 {
        self.uf_center2[usize::from(idx)][mv.idx()]
    }

    #[must_use]
    pub fn uf_center3_move(&self, idx: u16, mv: Move) -> u16 {
        self.uf_center3[usize::from(idx)][mv.idx()]
    }

    #[must_use]
    pub fn rl_center2_move(&self, idx: u16, mv: Move) -> u16 {
        self.rl_center2[usize::from(idx)][mv.idx()]
    }

    #[must_use]
    pub fn rl_center3_move(&self, idx: u16, mv: Move) -> u16 {
        self.rl_center3[usize::from(idx)][mv.idx()]
    }
}

fn write_u32(mut writer: impl Write, value: u32) -> io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}

fn read_u32(mut reader: impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

enum CenterOrbit {
    Uf,
    Rl,
}

#[derive(Clone, Copy)]
enum EdgeOrCenterOrbit {
    Edge,
    UfCenter,
    RlCenter,
}

fn build_corner_table(
    moves: &[FtoCubie; MOVE_COUNT],
    mut progress: Option<&mut dyn FnMut(usize) -> io::Result<()>>,
) -> io::Result<Vec<[u16; MOVE_COUNT]>> {
    let mut table = vec![[0; MOVE_COUNT]; CORNER_COUNT];
    for (rank, row) in table.iter_mut().enumerate() {
        let (cp, co) = unrank_corner(rank as u16);
        let state = FtoCubie::new(
            cp,
            co,
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
        );
        for (move_idx, mv) in moves.iter().enumerate() {
            let next = state.compose(mv);
            row[move_idx] = rank_corner(&next.cp, &next.co);
        }
        report_transition_rows(
            rank + 1,
            CORNER_COUNT,
            CORNER_TRANSITION_PROGRESS_INTERVAL,
            &mut progress,
        )?;
    }
    Ok(table)
}

fn build_edge_choice_table(
    moves: &[FtoCubie; MOVE_COUNT],
    mut progress: Option<&mut dyn FnMut(usize) -> io::Result<()>>,
) -> io::Result<Vec<[u16; MOVE_COUNT]>> {
    let mut table = vec![[0; MOVE_COUNT]; EDGE_CHOICE_COUNT];
    for (rank, row) in table.iter_mut().enumerate() {
        let bitmap = unrank_choice6(rank as u16);
        for (move_idx, mv) in moves.iter().enumerate() {
            row[move_idx] = rank_choice6(apply_choice6_bitmap(bitmap, &mv.ep));
        }
        report_transition_rows(
            rank + 1,
            EDGE_CHOICE_COUNT,
            TRANSITION_PROGRESS_INTERVAL,
            &mut progress,
        )?;
    }
    Ok(table)
}

fn build_center_table(
    moves: &[FtoCubie; MOVE_COUNT],
    orbit: CenterOrbit,
    mut progress: Option<&mut dyn FnMut(usize) -> io::Result<()>>,
) -> io::Result<Vec<[u32; MOVE_COUNT]>> {
    let mut table = vec![[0; MOVE_COUNT]; CENTER_COUNT];
    for (rank, row) in table.iter_mut().enumerate() {
        let colors = unrank_center_colors(rank as u32);
        for (move_idx, mv) in moves.iter().enumerate() {
            let perm = match orbit {
                CenterOrbit::Uf => mv.uf,
                CenterOrbit::Rl => mv.rl,
            };
            let next = apply_color_perm(&colors, &perm);
            row[move_idx] = rank_center_colors(&next);
        }
        report_transition_rows(
            rank + 1,
            CENTER_COUNT,
            TRANSITION_PROGRESS_INTERVAL,
            &mut progress,
        )?;
    }
    Ok(table)
}

fn build_color_table_u16(
    moves: &[FtoCubie; MOVE_COUNT],
    orbit: EdgeOrCenterOrbit,
    counts: &[u8],
    mut progress: Option<&mut dyn FnMut(usize) -> io::Result<()>>,
) -> io::Result<Vec<[u16; MOVE_COUNT]>> {
    let size = multiset_count(counts) as usize;
    let mut table = vec![[0; MOVE_COUNT]; size];
    for (rank, row) in table.iter_mut().enumerate() {
        let colors = unrank_multiset_colors(rank as u32, counts);
        for (move_idx, mv) in moves.iter().enumerate() {
            let next = apply_color_perm(&colors, move_perm(mv, orbit));
            row[move_idx] = rank_multiset_colors(&next, counts) as u16;
        }
        report_transition_rows(rank + 1, size, TRANSITION_PROGRESS_INTERVAL, &mut progress)?;
    }
    Ok(table)
}

fn build_color_table_u32(
    moves: &[FtoCubie; MOVE_COUNT],
    orbit: EdgeOrCenterOrbit,
    counts: &[u8],
    mut progress: Option<&mut dyn FnMut(usize) -> io::Result<()>>,
) -> io::Result<Vec<[u32; MOVE_COUNT]>> {
    let size = multiset_count(counts) as usize;
    let mut table = vec![[0; MOVE_COUNT]; size];
    for (rank, row) in table.iter_mut().enumerate() {
        let colors = unrank_multiset_colors(rank as u32, counts);
        for (move_idx, mv) in moves.iter().enumerate() {
            let next = apply_color_perm(&colors, move_perm(mv, orbit));
            row[move_idx] = rank_multiset_colors(&next, counts);
        }
        report_transition_rows(rank + 1, size, TRANSITION_PROGRESS_INTERVAL, &mut progress)?;
    }
    Ok(table)
}

fn report_transition_rows(
    done: usize,
    total: usize,
    interval: usize,
    progress: &mut Option<&mut dyn FnMut(usize) -> io::Result<()>>,
) -> io::Result<()> {
    if done % interval == 0 || done == total {
        if let Some(progress) = progress.as_deref_mut() {
            progress(done)?;
        }
    }
    Ok(())
}

fn move_perm(mv: &FtoCubie, orbit: EdgeOrCenterOrbit) -> &[u8; 12] {
    match orbit {
        EdgeOrCenterOrbit::Edge => &mv.ep,
        EdgeOrCenterOrbit::UfCenter => &mv.uf,
        EdgeOrCenterOrbit::RlCenter => &mv.rl,
    }
}

fn multiset_count(counts: &[u8]) -> u32 {
    let total = counts
        .iter()
        .map(|&count| usize::from(count))
        .sum::<usize>();
    factorial(total)
        / counts
            .iter()
            .map(|&count| factorial(usize::from(count)))
            .product::<u32>()
}

const fn factorial(n: usize) -> u32 {
    const FACT: [u32; 13] = [
        1,
        1,
        2,
        6,
        24,
        120,
        720,
        5_040,
        40_320,
        362_880,
        3_628_800,
        39_916_800,
        479_001_600,
    ];
    FACT[n]
}

#[cfg(test)]
mod tests {
    use crate::{FtoCubie, moves::Move, tables::TransitionTables};

    #[test]
    #[ignore = "builds full center transition tables"]
    fn transition_tables_match_cubie_moves_for_basic_sequence() {
        let tables = TransitionTables::build();
        let moves = [Move::R, Move::U, Move::Rp, Move::B, Move::Rw, Move::Rwp];
        let mut cubie = FtoCubie::solved();
        let mut coord = cubie.coord();

        for mv in moves {
            cubie = cubie.apply(mv);
            coord = tables.apply(coord, mv);
            assert_eq!(coord, cubie.coord());
        }
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;

    #[test]
    fn transition_progress_does_not_wrap_at_32_bit_products() {
        // 8,320 * 520,000 overflows u32; this is where browser progress reset.
        assert_eq!(
            transition_progress_weight(8_320, CORNER_COUNT, CORNER_TRANSITION_PROGRESS_WEIGHT),
            375_555
        );
        let mut previous = 0;
        for done in 0..=CORNER_COUNT {
            let progress =
                transition_progress_weight(done, CORNER_COUNT, CORNER_TRANSITION_PROGRESS_WEIGHT);
            assert!(progress >= previous);
            previous = progress;
        }
        assert_eq!(previous, CORNER_TRANSITION_PROGRESS_WEIGHT);
        assert_eq!(
            transition_progress_weight(369_600, 1_183_182, 480_000),
            149_941
        );
    }

    #[test]
    fn transition_build_stops_between_chunks_without_writing_a_cache() {
        let cancel = AtomicBool::new(false);
        let reports = std::sync::Mutex::new(Vec::new());
        let report = |name: &str, done: usize, _: usize| {
            reports.lock().unwrap().push((name.to_owned(), done));
            if done > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        };
        let error = TransitionTables::build_cancellable(Some(&report), Some(&cancel)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
        let reports = reports.lock().unwrap();
        assert!(reports.iter().all(|(name, _)| name == "corner"));
        assert!(reports.last().unwrap().1 < CORNER_TRANSITION_PROGRESS_WEIGHT);
        // Cancellation must not be mistaken for a cache miss and start rebuilding.
        let path = std::env::temp_dir().join(format!(
            "fto-cancelled-transitions-{}.tran",
            std::process::id()
        ));
        assert_eq!(
            TransitionTables::load_or_build_cancellable(&path, None, Some(&cancel))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(!path.exists());
        std::fs::write(&path, b"previous cache").unwrap();
        cancel.store(false, Ordering::Relaxed);
        let tables = TransitionTables {
            corner: Vec::new(),
            edge_choice: Vec::new(),
            edge3: Vec::new(),
            edge4: Vec::new(),
            uf_center: Vec::new(),
            rl_center: Vec::new(),
            uf_center2: Vec::new(),
            uf_center3: Vec::new(),
            rl_center2: Vec::new(),
            rl_center3: Vec::new(),
        };
        let stop_saving = |_: &str, _: usize, _: usize| {
            cancel.store(true, Ordering::Relaxed);
        };
        assert_eq!(
            tables
                .save_cancellable(&path, Some(&stop_saving), Some(&cancel))
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"previous cache");
        std::fs::remove_file(path).unwrap();
    }
}

fn check_cancel(cancel: Option<&AtomicBool>) -> io::Result<()> {
    if cancel.is_some_and(|token| token.load(Ordering::Relaxed)) {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "table generation cancelled",
        ))
    } else {
        Ok(())
    }
}
