//! Permission to change something in an app.
//!
//! octarr reads freely and writes only through the action kernel. A tentacle marks every request
//! it makes as a read or a write, and a write cannot be built without a [`WritePermit`]. The
//! kernel, a later part of the head, will be the only code that can make one, so until it exists
//! no code path can change anything in an app.

/// Proof that the action kernel allowed one write.
///
/// A permit has no public constructor, cannot be copied and is handed on by reference, so a
/// function that takes `&WritePermit` can only be reached from the kernel:
///
/// ```compile_fail,E0451
/// let permit = octarr_core::actions::WritePermit { _kernel: () };
/// ```
#[derive(Debug)]
pub struct WritePermit {
	_kernel: (),
}

#[cfg(feature = "test-support")]
impl WritePermit {
	/// A permit for tests of write calls against a mock. The `test-support` feature gates it, and
	/// only `[dev-dependencies]` turn that feature on, so no shipped binary holds this function.
	#[must_use]
	pub const fn for_tests() -> Self {
		Self { _kernel: () }
	}
}
