import unittest
from vartadb import VartaClient, VartaError


class TestVartaClient(unittest.TestCase):
    def test_requires_login_before_query(self) -> None:
        client = VartaClient("https://127.0.0.1:7443")
        with self.assertRaises(VartaError) as ctx:
            client.query("users.select(_id)")
        self.assertEqual(ctx.exception.code, "UNAUTHENTICATED")


if __name__ == "__main__":
    unittest.main()
