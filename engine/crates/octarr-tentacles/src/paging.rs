//! Reading a paged list that can change while it is read.
//!
//! The apps page by number: page 2 of size 50 is "records 51 to 100 as they are now". If a record
//! is added or removed between two requests the pages shift, and a walk sees one record twice or
//! misses one.
//!
//! [`collect`] reads on a best effort. It notices three signs of a shift (a record seen twice, a
//! total that changed between pages, a count that does not match the total) and then walks again
//! from the first page. An app that sends no total is read until a page that is not full, and
//! only a record seen twice shows a shift there. If the list keeps shifting, it returns what the last walk saw and says so
//! in [`Paged::shift_seen`].
//!
//! It cannot notice every shift, and no reader of numbered pages can. When one record leaves and
//! another arrives between two requests, the total stays the same and no record repeats: the walk
//! misses a record, keeps one that is gone, and sees nothing wrong. So a caller that must not act
//! on a record that only seems to be missing reads twice and acts on what both reads agree on, or
//! reads an endpoint that is not paged. A large page makes most lists one request, which cannot
//! shift at all.

use std::collections::HashSet;
use std::future::Future;
use std::hash::Hash;

use crate::http::Error;

/// One page as an app returned it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
	/// How many records the whole list holds, as the app counted for this page, or `None` when
	/// it sent no count. A count that is left out is not a count of zero: the list is then read
	/// until a page that is not full.
	pub total: Option<u64>,
	/// The records of this page.
	pub records: Vec<T>,
}

/// A whole list, read page by page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paged<T> {
	/// Every record, each once.
	pub records: Vec<T>,
	/// Whether the last walk saw the list shift under it: a record twice, a total that changed, or
	/// a count that did not match the total. When `true` a record may be missing.
	///
	/// `false` says only that none of those signs showed. It is not proof that the list held
	/// still: see the [module's documentation](self).
	pub shift_seen: bool,
	/// How many walks it took.
	pub walks: u32,
}

/// How to walk a list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Walk {
	/// Records per page. A large page makes most lists one request, which cannot shift.
	pub page_size: u32,
	/// How many times to walk before giving the last walk back as it is.
	pub max_walks: u32,
	/// The most pages one walk reads, so a total that is wrong cannot make it endless.
	pub max_pages: u32,
}

impl Default for Walk {
	fn default() -> Self {
		Self {
			page_size: 250,
			max_walks: 3,
			max_pages: 400,
		}
	}
}

/// Reads every page of a list, on a best effort: see the [module's documentation](self) for what
/// it can and cannot notice. `fetch` gets a page number, from 1, and the page size. `key` names a
/// record, so one seen twice is noticed.
pub async fn collect<T, K, F, Fut>(
	walk: Walk,
	key: impl Fn(&T) -> K,
	mut fetch: F,
) -> Result<Paged<T>, Error>
where
	K: Eq + Hash,
	F: FnMut(u32, u32) -> Fut,
	Fut: Future<Output = Result<Page<T>, Error>>,
{
	let mut walks = 0;

	loop {
		walks += 1;
		let (records, shift_seen) = walk_once(walk, &key, &mut fetch).await?;

		if !shift_seen || walks >= walk.max_walks.max(1) {
			return Ok(Paged {
				records,
				shift_seen,
				walks,
			});
		}
	}
}

async fn walk_once<T, K, F, Fut>(
	walk: Walk,
	key: &impl Fn(&T) -> K,
	fetch: &mut F,
) -> Result<(Vec<T>, bool), Error>
where
	K: Eq + Hash,
	F: FnMut(u32, u32) -> Fut,
	Fut: Future<Output = Result<Page<T>, Error>>,
{
	let page_size = walk.page_size.max(1);
	let mut seen = HashSet::new();
	let mut records = Vec::new();
	let mut total = None;
	let mut shift_seen = false;
	let mut complete = false;

	for number in 1..=walk.max_pages.max(1) {
		let page = fetch(number, page_size).await?;

		if let (Some(before), Some(now)) = (total, page.total)
			&& before != now
		{
			shift_seen = true;
		}

		total = page.total.or(total);
		let empty = page.records.is_empty();
		let full = u64::try_from(page.records.len()).is_ok_and(|held| held >= u64::from(page_size));
		let last = match page.total {
			Some(total) => u64::from(number) * u64::from(page_size) >= total,
			// Without a count, the list ends at the first page that is not full
			None => !full,
		};

		for record in page.records {
			if seen.insert(key(&record)) {
				records.push(record);
			} else {
				shift_seen = true;
			}
		}

		if empty || last {
			complete = true;
			break;
		}
	}

	let counted = u64::try_from(records.len()).ok();
	let miscounted = total.is_some_and(|total| counted != Some(total));

	Ok((records, shift_seen || !complete || miscounted))
}

#[cfg(test)]
mod tests {
	use std::cell::RefCell;

	use super::*;

	const SMALL: Walk = Walk {
		page_size: 2,
		max_walks: 3,
		max_pages: 10,
	};

	/// Serves `list` as it stands at each request, and counts the requests.
	fn serve(list: &RefCell<Vec<u32>>, number: u32, size: u32) -> Page<u32> {
		let list = list.borrow();
		let start = usize::try_from((number - 1) * size).unwrap_or(usize::MAX);
		let size = usize::try_from(size).unwrap_or(usize::MAX);

		Page {
			total: Some(u64::try_from(list.len()).unwrap_or(u64::MAX)),
			records: list.iter().skip(start).take(size).copied().collect(),
		}
	}

	#[tokio::test]
	async fn reads_every_page_of_a_still_list() -> Result<(), Error> {
		let list = RefCell::new(vec![1, 2, 3, 4, 5]);
		let requests = RefCell::new(0);

		let paged = collect(
			SMALL,
			|n| *n,
			|number, size| {
				*requests.borrow_mut() += 1;
				let page = serve(&list, number, size);
				async move { Ok(page) }
			},
		)
		.await?;

		assert_eq!(
			paged,
			Paged {
				records: vec![1, 2, 3, 4, 5],
				shift_seen: false,
				walks: 1
			}
		);
		assert_eq!(*requests.borrow(), 3);
		Ok(())
	}

	#[tokio::test]
	async fn reads_an_empty_list_in_one_request() -> Result<(), Error> {
		let list = RefCell::new(Vec::new());

		let paged = collect(
			SMALL,
			|n| *n,
			|number, size| {
				let page = serve(&list, number, size);
				async move { Ok(page) }
			},
		)
		.await?;

		assert_eq!(
			paged,
			Paged {
				records: Vec::new(),
				shift_seen: false,
				walks: 1
			}
		);
		Ok(())
	}

	#[tokio::test]
	async fn reads_a_list_without_a_total_until_a_page_that_is_not_full() -> Result<(), Error> {
		let uncounted = |list: &'static [u32], number: u32, size: u32| Page {
			total: None,
			records: list
				.chunks(usize::try_from(size).unwrap_or(usize::MAX))
				.nth(usize::try_from(number - 1).unwrap_or(usize::MAX))
				.unwrap_or_default()
				.to_vec(),
		};
		let requests = RefCell::new(0);

		let odd = collect(
			SMALL,
			|n| *n,
			|number, size| {
				*requests.borrow_mut() += 1;
				let page = uncounted(&[1, 2, 3, 4, 5], number, size);
				async move { Ok(page) }
			},
		)
		.await?;
		let after_odd = requests.replace(0);
		// The last page is full, so only the empty one after it says that the list is over
		let even = collect(
			SMALL,
			|n| *n,
			|number, size| {
				*requests.borrow_mut() += 1;
				let page = uncounted(&[1, 2, 3, 4], number, size);
				async move { Ok(page) }
			},
		)
		.await?;

		assert_eq!(
			odd,
			Paged {
				records: vec![1, 2, 3, 4, 5],
				shift_seen: false,
				walks: 1
			}
		);
		assert_eq!(after_odd, 3);
		assert_eq!(
			even,
			Paged {
				records: vec![1, 2, 3, 4],
				shift_seen: false,
				walks: 1
			}
		);
		assert_eq!(*requests.borrow(), 3);
		Ok(())
	}

	#[tokio::test]
	async fn walks_again_when_a_record_is_removed_under_it() -> Result<(), Error> {
		let list = RefCell::new(vec![1, 2, 3, 4, 5]);
		let requests = RefCell::new(0);

		// Record 1 goes after the first page is read, so record 3 slides onto page 1 and a
		// single walk would never see it
		let paged = collect(
			SMALL,
			|n| *n,
			|number, size| {
				*requests.borrow_mut() += 1;
				let page = serve(&list, number, size);
				if *requests.borrow() == 1 {
					list.borrow_mut().remove(0);
				}
				async move { Ok(page) }
			},
		)
		.await?;

		assert_eq!(
			paged,
			Paged {
				records: vec![2, 3, 4, 5],
				shift_seen: false,
				walks: 2
			}
		);
		Ok(())
	}

	#[tokio::test]
	async fn walks_again_when_a_record_is_added_under_it() -> Result<(), Error> {
		let list = RefCell::new(vec![1, 2, 3, 4]);
		let requests = RefCell::new(0);

		// A record lands in front after the first page, so record 2 shows again on page 2
		let paged = collect(
			SMALL,
			|n| *n,
			|number, size| {
				*requests.borrow_mut() += 1;
				let page = serve(&list, number, size);
				if *requests.borrow() == 1 {
					list.borrow_mut().insert(0, 9);
				}
				async move { Ok(page) }
			},
		)
		.await?;

		assert_eq!(
			paged,
			Paged {
				records: vec![9, 1, 2, 3, 4],
				shift_seen: false,
				walks: 2
			}
		);
		Ok(())
	}

	/// The limit of numbered pages, written down as a test so nobody takes the flag for more than
	/// it is.
	#[tokio::test]
	async fn cannot_see_a_shift_that_keeps_the_total_and_repeats_nothing() -> Result<(), Error> {
		let list = RefCell::new(vec![1, 2, 3, 4]);

		// After the first page, record 1 leaves and record 5 arrives. The second page is then
		// [4, 5]: record 3 slid onto the first page, which was already read
		let paged = collect(
			SMALL,
			|n| *n,
			|number, size| {
				let page = serve(&list, number, size);
				*list.borrow_mut() = vec![2, 3, 4, 5];
				async move { Ok(page) }
			},
		)
		.await?;

		assert_eq!(
			paged,
			Paged {
				records: vec![1, 2, 4, 5],
				shift_seen: false,
				walks: 1
			},
			"record 3 was missed, record 1 is gone, and no sign showed"
		);
		Ok(())
	}

	#[tokio::test]
	async fn says_so_when_the_list_never_holds_still() -> Result<(), Error> {
		let list = RefCell::new(vec![1, 2, 3, 4, 5, 6]);

		// The first record moves to the end after every request, so every walk misses a record
		// and sees another twice
		let paged = collect(
			SMALL,
			|n| *n,
			|number, size| {
				let page = serve(&list, number, size);
				list.borrow_mut().rotate_left(1);
				async move { Ok(page) }
			},
		)
		.await?;

		assert!(paged.shift_seen);
		assert_eq!(paged.walks, 3);
		Ok(())
	}

	#[tokio::test]
	async fn stops_at_the_page_limit_when_the_total_lies() -> Result<(), Error> {
		let requests = RefCell::new(0);
		let walk = Walk {
			page_size: 1,
			max_walks: 1,
			max_pages: 4,
		};

		let paged = collect(
			walk,
			|n| *n,
			|number, _| {
				*requests.borrow_mut() += 1;
				async move {
					Ok(Page {
						total: Some(1_000_000),
						records: vec![number],
					})
				}
			},
		)
		.await?;

		assert!(paged.shift_seen);
		assert_eq!(*requests.borrow(), 4);
		Ok(())
	}

	#[tokio::test]
	async fn passes_an_error_on() {
		let result = collect(SMALL, |n: &u32| *n, |_, _| async { Err(Error::Timeout) }).await;

		assert_eq!(result, Err(Error::Timeout));
	}
}
